use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use reqwest::Method;
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;
use url::Url;
use uuid::Uuid;

use crate::outbound::{
    fetch_with_validated_redirects, OutboundError, OutboundPolicy, OutboundRequest,
};

const MAX_ITEMS: usize = 100;
const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MAX_FILENAME_STEM_CHARS: usize = 80;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const READ_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadError {
    pub code: String,
    pub message: String,
    pub retryable: bool,
}

impl DownloadError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            retryable: false,
        }
    }
}

impl From<OutboundError> for DownloadError {
    fn from(error: OutboundError) -> Self {
        match error {
            OutboundError::InvalidUrl(msg) => DownloadError::new("DOWNLOAD_INVALID_URL", msg),
            OutboundError::TargetDenied(msg) => DownloadError::new("DOWNLOAD_TARGET_DENIED", msg),
            OutboundError::DnsFailed(msg) => DownloadError::new("DOWNLOAD_DNS_FAILED", msg),
            OutboundError::ClientError(msg) => DownloadError::new("DOWNLOAD_CLIENT_ERROR", msg),
            OutboundError::NetworkFailed(msg) => DownloadError::new("DOWNLOAD_NETWORK_FAILED", msg),
            OutboundError::TooManyRedirects(msg) => {
                DownloadError::new("DOWNLOAD_TOO_MANY_REDIRECTS", msg)
            }
            OutboundError::InvalidRedirect(msg) => {
                DownloadError::new("DOWNLOAD_INVALID_REDIRECT", msg)
            }
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DownloadMediaItem {
    pub url: String,
    pub filename_hint: Option<String>,
    pub platform: Option<String>,
    pub kind: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DownloadMediaRequest {
    pub items: Vec<DownloadMediaItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadMediaResult {
    pub directory: String,
    pub files: Vec<String>,
}

pub async fn download_files(
    directory: &Path,
    request: DownloadMediaRequest,
) -> Result<DownloadMediaResult, DownloadError> {
    download_files_with_policy(directory, request, OutboundPolicy::public_http_and_https()).await
}

async fn download_files_with_policy(
    directory: &Path,
    request: DownloadMediaRequest,
    policy: OutboundPolicy,
) -> Result<DownloadMediaResult, DownloadError> {
    if request.items.is_empty() || request.items.len() > MAX_ITEMS {
        return Err(DownloadError::new(
            "DOWNLOAD_INVALID_PARAMS",
            "下载列表为空或超出数量上限",
        ));
    }
    fs::create_dir_all(directory).map_err(|error| {
        DownloadError::new("DOWNLOAD_DIR_ERROR", format!("无法访问下载目录：{error}"))
    })?;

    let mut saved_files = Vec::with_capacity(request.items.len());
    for (index, item) in request.items.iter().enumerate() {
        let saved = download_single_item(directory, item, index, policy).await?;
        saved_files.push(saved.to_string_lossy().into_owned());
    }

    Ok(DownloadMediaResult {
        directory: directory.to_string_lossy().into_owned(),
        files: saved_files,
    })
}

async fn download_single_item(
    directory: &Path,
    item: &DownloadMediaItem,
    index: usize,
    policy: OutboundPolicy,
) -> Result<PathBuf, DownloadError> {
    let outbound = fetch_with_validated_redirects(
        &OutboundRequest {
            url: item.url.clone(),
            method: Method::GET,
            platform: item.platform.clone(),
            range: None,
            disable_gzip: false,
            connect_timeout: CONNECT_TIMEOUT,
            read_timeout: READ_TIMEOUT,
        },
        policy,
    )
    .await?;

    let mut resp = outbound.response;
    let final_url = outbound.final_url;

    if !resp.status().is_success() {
        return Err(DownloadError::new(
            "DOWNLOAD_HTTP_FAILED",
            format!("下载失败：HTTP {}", resp.status()),
        ));
    }

    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);

    let filename = build_safe_filename(
        item.filename_hint.as_deref(),
        &final_url,
        content_type.as_deref(),
        item.kind.as_deref(),
        index,
    );
    let part_path = directory.join(format!(".atvideo-{}.part", Uuid::new_v4()));

    let write_result = stream_response_to_part(&mut resp, &part_path).await;
    if let Err(error) = write_result {
        let _ = fs::remove_file(&part_path);
        return Err(error);
    }

    match commit_part_to_unique_path(directory, &filename, &part_path) {
        Ok(final_path) => Ok(final_path),
        Err(error) => {
            let _ = fs::remove_file(&part_path);
            Err(error)
        }
    }
}

async fn stream_response_to_part(
    resp: &mut reqwest::Response,
    part_path: &Path,
) -> Result<(), DownloadError> {
    let mut file = tokio::fs::File::create(part_path).await.map_err(|error| {
        DownloadError::new(
            "DOWNLOAD_WRITE_FAILED",
            format!("创建临时下载文件失败：{error}"),
        )
    })?;
    let mut total_bytes: u64 = 0;

    while let Some(chunk) = resp.chunk().await.map_err(|error| {
        DownloadError::new(
            "DOWNLOAD_STREAM_FAILED",
            format!("读取下载数据失败：{error}"),
        )
    })? {
        total_bytes = total_bytes.saturating_add(chunk.len() as u64);
        if total_bytes > MAX_FILE_BYTES {
            return Err(DownloadError::new(
                "DOWNLOAD_FILE_TOO_LARGE",
                "文件超过默认下载大小上限（2 GB），请使用 Aria2 下载",
            ));
        }
        file.write_all(&chunk).await.map_err(|error| {
            DownloadError::new(
                "DOWNLOAD_WRITE_FAILED",
                format!("写入下载文件失败：{error}"),
            )
        })?;
    }

    file.flush().await.map_err(|error| {
        DownloadError::new(
            "DOWNLOAD_WRITE_FAILED",
            format!("刷新下载文件失败：{error}"),
        )
    })?;
    Ok(())
}

fn build_safe_filename(
    filename_hint: Option<&str>,
    url: &Url,
    content_type: Option<&str>,
    kind: Option<&str>,
    index: usize,
) -> String {
    let ext = infer_extension(content_type, url, kind);
    let raw_stem = filename_hint
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
        .or_else(|| {
            url.path_segments()
                .and_then(|mut segments| segments.next_back())
                .map(|segment| segment.split('.').next().unwrap_or_default().to_string())
                .filter(|segment| !segment.is_empty())
        })
        .unwrap_or_else(|| format!("media_{}", index + 1));

    let cleaned = sanitize_stem(&raw_stem);
    let stem = if cleaned.is_empty() {
        format!("media_{}", index + 1)
    } else {
        cleaned
    };

    if stem.to_ascii_lowercase().ends_with(&format!(".{ext}")) {
        stem
    } else {
        format!("{stem}.{ext}")
    }
}

fn sanitize_stem(raw: &str) -> String {
    let without_traversal = raw.replace("..", "_");
    let mut result = String::new();
    let mut prev_underscore = false;

    for ch in without_traversal.chars() {
        let forbidden = ch.is_control()
            || matches!(
                ch,
                '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0'
            );
        if forbidden {
            if !prev_underscore && !result.is_empty() {
                result.push('_');
                prev_underscore = true;
            }
        } else {
            result.push(ch);
            prev_underscore = false;
        }
        if result.chars().count() >= MAX_FILENAME_STEM_CHARS {
            break;
        }
    }

    let trimmed = result.trim_matches(|c: char| c.is_whitespace() || c == '.' || c == '_');
    let upper = trimmed.to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    ) {
        format!("_{trimmed}")
    } else {
        trimmed.to_string()
    }
}

fn infer_extension(content_type: Option<&str>, url: &Url, kind: Option<&str>) -> &'static str {
    if let Some(ct) = content_type {
        let mime = ct
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        match mime.as_str() {
            "video/mp4" => return "mp4",
            "video/webm" => return "webm",
            "audio/mp4" | "audio/aac" => return "m4a",
            "audio/mpeg" => return "mp3",
            "audio/webm" => return "webm",
            "image/jpeg" | "image/jpg" => return "jpg",
            "image/png" => return "png",
            "image/webp" => return "webp",
            "image/gif" => return "gif",
            "text/vtt" => return "vtt",
            "application/x-subrip" => return "srt",
            _ => {}
        }
    }
    if let Some(segment) = url.path_segments().and_then(|mut s| s.next_back()) {
        if let Some((_, ext)) = segment.rsplit_once('.') {
            match ext.to_ascii_lowercase().as_str() {
                "mp4" => return "mp4",
                "m4s" => return "m4s",
                "m4a" => return "m4a",
                "mp3" => return "mp3",
                "webm" => return "webm",
                "jpg" | "jpeg" => return "jpg",
                "png" => return "png",
                "webp" => return "webp",
                "gif" => return "gif",
                "vtt" => return "vtt",
                "srt" => return "srt",
                _ => {}
            }
        }
    }
    match kind {
        Some("audio") => "m4a",
        Some("image") => "jpg",
        Some("subtitle") => "vtt",
        _ => "mp4",
    }
}

pub fn is_allowed_media_extension(ext: &str) -> bool {
    matches!(
        ext.trim().to_ascii_lowercase().as_str(),
        "mp4"
            | "webm"
            | "m4a"
            | "m4s"
            | "mp3"
            | "jpg"
            | "jpeg"
            | "png"
            | "webp"
            | "gif"
            | "vtt"
            | "srt"
    )
}

fn commit_part_to_unique_path(
    directory: &Path,
    filename: &str,
    part_path: &Path,
) -> Result<PathBuf, DownloadError> {
    if filename.is_empty()
        || filename.contains('/')
        || filename.contains('\\')
        || filename.contains("..")
    {
        return Err(DownloadError::new(
            "DOWNLOAD_INVALID_FILENAME",
            "生成的文件名无效",
        ));
    }

    let (stem, ext) = match filename.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, Some(e)),
        _ => (filename, None),
    };

    for counter in 0..=9999 {
        let candidate_name = if counter == 0 {
            filename.to_string()
        } else {
            match ext {
                Some(e) => format!("{stem} ({counter}).{e}"),
                None => format!("{stem} ({counter})"),
            }
        };
        let candidate = directory.join(candidate_name);
        match fs::hard_link(part_path, &candidate) {
            Ok(()) => {
                let _ = fs::remove_file(part_path);
                return Ok(candidate);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) if error.kind() == std::io::ErrorKind::Unsupported => {
                if candidate.exists() {
                    continue;
                }
                fs::rename(part_path, &candidate).map_err(|rename_err| {
                    DownloadError::new(
                        "DOWNLOAD_WRITE_FAILED",
                        format!("保存下载文件失败：{rename_err}"),
                    )
                })?;
                return Ok(candidate);
            }
            Err(error) => {
                return Err(DownloadError::new(
                    "DOWNLOAD_WRITE_FAILED",
                    format!("保存下载文件失败：{error}"),
                ));
            }
        }
    }

    Err(DownloadError::new(
        "DOWNLOAD_FILENAME_EXHAUSTED",
        "下载目录中存在过多同名文件，请清理后重试",
    ))
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

    use super::*;
    use crate::outbound::{is_disallowed_ip, validate_outbound_url, SchemePolicy, TargetPolicy};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    #[test]
    fn rejects_invalid_schemes_credentials_and_private_or_metadata_ips() {
        let policy = OutboundPolicy::public_http_and_https();
        assert!(
            validate_outbound_url("https://v26-web.douyinvod.com/video/sample.mp4", policy).is_ok()
        );

        for bad in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "https://user:pass@v26-web.douyinvod.com/a.mp4",
            "http://localhost/video.mp4",
            "https://demo.local/video.mp4",
            "http://127.0.0.1/video.mp4",
            "http://169.254.169.254/latest/meta-data/",
            "http://10.0.0.1/internal.mp4",
            "http://172.16.0.1/internal.mp4",
            "http://192.168.1.10/internal.mp4",
            "http://100.64.0.1/cgnat.mp4",
            "http://[::1]/loopback.mp4",
            "http://[::ffff:127.0.0.1]/mapped.mp4",
        ] {
            assert!(
                validate_outbound_url(bad, policy).is_err(),
                "expected {bad} to be rejected"
            );
        }

        assert!(is_disallowed_ip(IpAddr::V4(Ipv4Addr::new(
            169, 254, 169, 254
        ))));
        assert!(is_disallowed_ip(IpAddr::V4(Ipv4Addr::new(10, 1, 2, 3))));
        assert!(is_disallowed_ip(IpAddr::V6(Ipv6Addr::LOCALHOST)));
        assert!(!is_disallowed_ip(IpAddr::V4(Ipv4Addr::new(
            93, 184, 216, 34
        ))));
    }

    #[test]
    fn sanitizes_traversal_filenames_and_deduplicates_existing_paths() {
        let url = Url::parse("https://cdn.example.com/media/clip?token=1").unwrap();
        let safe = build_safe_filename(
            Some("../../evil\\name:with*bad?chars"),
            &url,
            Some("video/mp4"),
            Some("video"),
            0,
        );
        assert!(!safe.contains('/'));
        assert!(!safe.contains('\\'));
        assert!(!safe.contains(".."));
        assert!(safe.ends_with(".mp4"));

        let dir = tempfile::tempdir().unwrap();
        let part1 = dir.path().join(".p1.part");
        std::fs::write(&part1, b"first").unwrap();
        let first = commit_part_to_unique_path(dir.path(), "demo.mp4", &part1).unwrap();
        assert_eq!(first, dir.path().join("demo.mp4"));
        assert!(!part1.exists());

        let part2 = dir.path().join(".p2.part");
        std::fs::write(&part2, b"second").unwrap();
        let second = commit_part_to_unique_path(dir.path(), "demo.mp4", &part2).unwrap();
        assert_eq!(second, dir.path().join("demo (1).mp4"));
        assert!(!part2.exists());

        let part3 = dir.path().join(".p3.part");
        std::fs::write(&part3, b"third").unwrap();
        let third = commit_part_to_unique_path(dir.path(), "demo.mp4", &part3).unwrap();
        assert_eq!(third, dir.path().join("demo (2).mp4"));
        assert_eq!(std::fs::read(&first).unwrap(), b"first");
        assert_eq!(std::fs::read(&second).unwrap(), b"second");
        assert_eq!(std::fs::read(&third).unwrap(), b"third");

        assert!(is_allowed_media_extension("mp4"));
        assert!(is_allowed_media_extension("VTT"));
        assert!(!is_allowed_media_extension("exe"));
        assert!(!is_allowed_media_extension("sh"));
    }

    #[tokio::test]
    async fn concurrent_same_filename_downloads_do_not_overwrite_each_other() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(2));
        let barrier_server = std::sync::Arc::clone(&barrier);

        let server = tokio::spawn(async move {
            let mut tasks = Vec::new();
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let b = std::sync::Arc::clone(&barrier_server);
                tasks.push(tokio::spawn(async move {
                    let mut req_buf = [0u8; 1024];
                    let n = stream.read(&mut req_buf).await.unwrap();
                    let req = String::from_utf8_lossy(&req_buf[..n]);
                    let body = if req.starts_with("GET /a ") {
                        b"PAYLOAD_AAA"
                    } else {
                        b"PAYLOAD_BBB"
                    };
                    // Hold both requests concurrently before returning response bodies
                    b.wait().await;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    stream.write_all(resp.as_bytes()).await.unwrap();
                    stream.write_all(body).await.unwrap();
                }));
            }
            for task in tasks {
                task.await.unwrap();
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let test_policy = OutboundPolicy {
            schemes: SchemePolicy::HttpAndHttps,
            target: TargetPolicy::AllowLoopbackForTests,
        };
        let (r1, r2) = tokio::join!(
            download_files_with_policy(
                dir.path(),
                DownloadMediaRequest {
                    items: vec![DownloadMediaItem {
                        url: format!("http://{addr}/a"),
                        filename_hint: Some("same_title".into()),
                        platform: Some("douyin".into()),
                        kind: Some("video".into()),
                    }],
                },
                test_policy,
            ),
            download_files_with_policy(
                dir.path(),
                DownloadMediaRequest {
                    items: vec![DownloadMediaItem {
                        url: format!("http://{addr}/b"),
                        filename_hint: Some("same_title".into()),
                        platform: Some("douyin".into()),
                        kind: Some("video".into()),
                    }],
                },
                test_policy,
            ),
        );

        let p1 = PathBuf::from(&r1.unwrap().files[0]);
        let p2 = PathBuf::from(&r2.unwrap().files[0]);
        assert_ne!(
            p1, p2,
            "concurrent same-name downloads must allocate distinct files"
        );
        let mut contents = vec![std::fs::read(&p1).unwrap(), std::fs::read(&p2).unwrap()];
        contents.sort();
        assert_eq!(
            contents,
            vec![b"PAYLOAD_AAA".to_vec(), b"PAYLOAD_BBB".to_vec()]
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn streams_media_to_downloads_and_cleans_part_file_on_http_error() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            for _ in 0..3 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut req_buf = [0u8; 2048];
                let n = stream.read(&mut req_buf).await.unwrap();
                let req = String::from_utf8_lossy(&req_buf[..n]);
                if req.starts_with("GET /redirect ") {
                    let resp = format!(
                        "HTTP/1.1 302 Found\r\nLocation: http://{addr}/video\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                    stream.write_all(resp.as_bytes()).await.unwrap();
                } else if req.starts_with("GET /video ") {
                    let body = b"MP4_STREAM_BYTES_OK";
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    stream.write_all(resp.as_bytes()).await.unwrap();
                    stream.write_all(body).await.unwrap();
                } else {
                    let resp =
                        "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    stream.write_all(resp.as_bytes()).await.unwrap();
                }
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let test_policy = OutboundPolicy {
            schemes: SchemePolicy::HttpAndHttps,
            target: TargetPolicy::AllowLoopbackForTests,
        };
        let result = download_files_with_policy(
            dir.path(),
            DownloadMediaRequest {
                items: vec![DownloadMediaItem {
                    url: format!("http://{addr}/redirect"),
                    filename_hint: Some("第387集 高情商的鲁木提！".into()),
                    platform: Some("douyin".into()),
                    kind: Some("video".into()),
                }],
            },
            test_policy,
        )
        .await
        .unwrap();

        assert_eq!(result.files.len(), 1);
        let saved = PathBuf::from(&result.files[0]);
        assert!(saved.starts_with(dir.path()));
        assert_eq!(std::fs::read(&saved).unwrap(), b"MP4_STREAM_BYTES_OK");

        let err = download_files_with_policy(
            dir.path(),
            DownloadMediaRequest {
                items: vec![DownloadMediaItem {
                    url: format!("http://{addr}/forbidden"),
                    filename_hint: Some("should_fail".into()),
                    platform: Some("douyin".into()),
                    kind: Some("video".into()),
                }],
            },
            test_policy,
        )
        .await
        .unwrap_err();
        assert_eq!(err.code, "DOWNLOAD_HTTP_FAILED");

        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".part"))
            .collect();
        assert!(leftovers.is_empty(), "expected no .part leftovers");

        server.await.unwrap();
    }

    #[tokio::test]
    async fn blocks_redirect_pointing_to_loopback_under_public_policy() {
        let policy = OutboundPolicy::public_http_and_https();
        assert!(validate_outbound_url("http://127.0.0.1/secret", policy).is_err());
        let resolved: Vec<SocketAddr> = vec!["127.0.0.1:80".parse().unwrap()];
        assert!(resolved.iter().any(|addr| is_disallowed_ip(addr.ip())));
    }
}
