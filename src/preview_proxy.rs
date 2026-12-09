use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use reqwest::{
    header::{CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE},
    Method, StatusCode,
};
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{OnceCell, Semaphore},
};
use url::Url;
use uuid::Uuid;

use crate::outbound::{
    fetch_with_validated_redirects, validate_outbound_url, OutboundError, OutboundPolicy,
    OutboundRequest,
};

const MAX_REGISTERED_STREAMS: usize = 32;
const STREAM_TTL: Duration = Duration::from_secs(30 * 60);
const MAX_CONCURRENT_CONNECTIONS: usize = 16;
const MAX_HEADER_BYTES: usize = 8192;
const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(10);
const UPSTREAM_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const UPSTREAM_READ_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewProxyError {
    pub code: String,
    pub message: String,
    pub retryable: bool,
}

impl PreviewProxyError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            retryable: false,
        }
    }
}

impl From<OutboundError> for PreviewProxyError {
    fn from(error: OutboundError) -> Self {
        match error {
            OutboundError::InvalidUrl(msg) => PreviewProxyError::new("PREVIEW_INVALID_URL", msg),
            OutboundError::TargetDenied(msg) => {
                PreviewProxyError::new("PREVIEW_TARGET_DENIED", msg)
            }
            OutboundError::DnsFailed(msg) => PreviewProxyError::new("PREVIEW_DNS_FAILED", msg),
            OutboundError::ClientError(msg) => PreviewProxyError::new("PREVIEW_CLIENT_ERROR", msg),
            OutboundError::NetworkFailed(msg) => {
                PreviewProxyError::new("PREVIEW_NETWORK_FAILED", msg)
            }
            OutboundError::TooManyRedirects(msg) => {
                PreviewProxyError::new("PREVIEW_TOO_MANY_REDIRECTS", msg)
            }
            OutboundError::InvalidRedirect(msg) => {
                PreviewProxyError::new("PREVIEW_INVALID_REDIRECT", msg)
            }
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PreviewStreamRequest {
    pub url: String,
    pub platform: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewStreamHandle {
    pub stream_id: String,
    pub stream_url: String,
}

#[derive(Debug, Clone)]
struct StreamEntry {
    url: Url,
    platform: Option<String>,
    created_at: Instant,
    seq: u64,
}

struct StreamRegistry {
    entries: HashMap<String, StreamEntry>,
    max_streams: usize,
    ttl: Duration,
    next_seq: u64,
}

impl StreamRegistry {
    fn new(max_streams: usize, ttl: Duration) -> Self {
        Self {
            entries: HashMap::new(),
            max_streams: max_streams.max(1),
            ttl,
            next_seq: 0,
        }
    }

    fn prune_expired(&mut self, now: Instant) {
        self.entries
            .retain(|_, entry| now.saturating_duration_since(entry.created_at) < self.ttl);
    }

    fn insert(&mut self, url: Url, platform: Option<String>, now: Instant) -> String {
        self.prune_expired(now);
        while self.entries.len() >= self.max_streams {
            if let Some(oldest_key) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| (entry.created_at, entry.seq))
                .map(|(key, _)| key.clone())
            {
                self.entries.remove(&oldest_key);
            } else {
                break;
            }
        }
        let token = Uuid::new_v4().to_string();
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        self.entries.insert(
            token.clone(),
            StreamEntry {
                url,
                platform,
                created_at: now,
                seq,
            },
        );
        token
    }

    fn get(&mut self, token: &str, now: Instant) -> Option<StreamEntry> {
        self.prune_expired(now);
        self.entries.get(token).cloned()
    }

    fn remove(&mut self, token: &str) {
        self.entries.remove(token);
    }
}

struct RunningProxy {
    port: u16,
    registry: Arc<Mutex<StreamRegistry>>,
}

pub struct PreviewProxyService {
    policy: OutboundPolicy,
    max_streams: usize,
    max_connections: usize,
    ttl: Duration,
    running: OnceCell<Arc<RunningProxy>>,
}

impl Default for PreviewProxyService {
    fn default() -> Self {
        Self::new()
    }
}

impl PreviewProxyService {
    pub fn new() -> Self {
        Self {
            policy: OutboundPolicy::public_https_only(),
            max_streams: MAX_REGISTERED_STREAMS,
            max_connections: MAX_CONCURRENT_CONNECTIONS,
            ttl: STREAM_TTL,
            running: OnceCell::new(),
        }
    }

    #[cfg(test)]
    fn with_config(
        policy: OutboundPolicy,
        max_streams: usize,
        max_connections: usize,
        ttl: Duration,
    ) -> Self {
        Self {
            policy,
            max_streams,
            max_connections: max_connections.max(1),
            ttl,
            running: OnceCell::new(),
        }
    }

    pub async fn create_stream(
        &self,
        request: PreviewStreamRequest,
    ) -> Result<PreviewStreamHandle, PreviewProxyError> {
        let validated_url = validate_outbound_url(&request.url, self.policy)?;
        let running = self.ensure_started().await?;
        let stream_id = {
            let mut registry = running.registry.lock().map_err(|_| {
                PreviewProxyError::new("PREVIEW_INTERNAL_ERROR", "预览注册表锁异常")
            })?;
            registry.insert(validated_url, request.platform, Instant::now())
        };
        Ok(PreviewStreamHandle {
            stream_url: format!("http://127.0.0.1:{}/stream/{}", running.port, stream_id),
            stream_id,
        })
    }

    pub async fn release_stream(&self, stream_id: &str) -> Result<(), PreviewProxyError> {
        let Some(running) = self.running.get() else {
            return Ok(());
        };
        let mut registry = running
            .registry
            .lock()
            .map_err(|_| PreviewProxyError::new("PREVIEW_INTERNAL_ERROR", "预览注册表锁异常"))?;
        registry.remove(stream_id.trim());
        Ok(())
    }

    async fn ensure_started(&self) -> Result<&Arc<RunningProxy>, PreviewProxyError> {
        let policy = self.policy;
        let max_streams = self.max_streams;
        let max_connections = self.max_connections;
        let ttl = self.ttl;
        self.running
            .get_or_try_init(|| async move {
                let listener = TcpListener::bind("127.0.0.1:0").await.map_err(|error| {
                    PreviewProxyError::new(
                        "PREVIEW_SERVER_START_FAILED",
                        format!("启动本地预览代理失败：{error}"),
                    )
                })?;
                let port = listener
                    .local_addr()
                    .map_err(|error| {
                        PreviewProxyError::new(
                            "PREVIEW_SERVER_START_FAILED",
                            format!("获取本地预览代理端口失败：{error}"),
                        )
                    })?
                    .port();
                let registry = Arc::new(Mutex::new(StreamRegistry::new(max_streams, ttl)));
                let running = Arc::new(RunningProxy {
                    port,
                    registry: Arc::clone(&registry),
                });
                let semaphore = Arc::new(Semaphore::new(max_connections));
                tokio::spawn(accept_loop(listener, port, registry, policy, semaphore));
                Ok(running)
            })
            .await
    }
}

async fn accept_loop(
    listener: TcpListener,
    bound_port: u16,
    registry: Arc<Mutex<StreamRegistry>>,
    policy: OutboundPolicy,
    semaphore: Arc<Semaphore>,
) {
    loop {
        let Ok((mut socket, _)) = listener.accept().await else {
            tokio::time::sleep(Duration::from_millis(50)).await;
            continue;
        };
        let Ok(permit) = semaphore.clone().try_acquire_owned() else {
            tokio::spawn(async move {
                let mut drain = [0u8; 1024];
                let _ =
                    tokio::time::timeout(Duration::from_millis(50), socket.read(&mut drain)).await;
                let _ = write_simple_error(
                    &mut socket,
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Service Unavailable",
                    None,
                )
                .await;
                let _ = socket.shutdown().await;
            });
            continue;
        };
        let registry = Arc::clone(&registry);
        tokio::spawn(async move {
            let _permit = permit;
            handle_connection(socket, bound_port, registry, policy).await;
        });
    }
}

enum ParseError {
    Empty,
    BadRequest,
    MethodNotAllowed,
    Forbidden,
    NotFound,
}

struct ParsedRequest {
    method: Method,
    stream_id: String,
    range: Option<String>,
}

async fn handle_connection(
    mut socket: TcpStream,
    bound_port: u16,
    registry: Arc<Mutex<StreamRegistry>>,
    policy: OutboundPolicy,
) {
    let raw_headers = match read_request_headers(&mut socket).await {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return,
        Err(status) => {
            let _ = write_simple_error(
                &mut socket,
                status,
                status.canonical_reason().unwrap_or("Bad Request"),
                None,
            )
            .await;
            return;
        }
    };

    let parsed = match parse_http_request(&raw_headers, bound_port) {
        Ok(req) => req,
        Err(ParseError::Empty) => return,
        Err(ParseError::BadRequest) => {
            let _ =
                write_simple_error(&mut socket, StatusCode::BAD_REQUEST, "Bad Request", None).await;
            return;
        }
        Err(ParseError::MethodNotAllowed) => {
            let _ = write_simple_error(
                &mut socket,
                StatusCode::METHOD_NOT_ALLOWED,
                "Method Not Allowed",
                Some("Allow: GET, HEAD\r\n"),
            )
            .await;
            return;
        }
        Err(ParseError::Forbidden) => {
            let _ = write_simple_error(&mut socket, StatusCode::FORBIDDEN, "Forbidden", None).await;
            return;
        }
        Err(ParseError::NotFound) => {
            let _ = write_simple_error(&mut socket, StatusCode::NOT_FOUND, "Not Found", None).await;
            return;
        }
    };

    let entry = {
        let Ok(mut guard) = registry.lock() else {
            let _ = write_simple_error(
                &mut socket,
                StatusCode::INTERNAL_SERVER_ERROR,
                "Internal Server Error",
                None,
            )
            .await;
            return;
        };
        guard.get(&parsed.stream_id, Instant::now())
    };
    let Some(entry) = entry else {
        let _ = write_simple_error(&mut socket, StatusCode::NOT_FOUND, "Not Found", None).await;
        return;
    };

    let outbound = match fetch_with_validated_redirects(
        &OutboundRequest {
            url: entry.url.to_string(),
            method: parsed.method.clone(),
            platform: entry.platform.clone(),
            range: parsed.range.clone(),
            disable_gzip: true,
            connect_timeout: UPSTREAM_CONNECT_TIMEOUT,
            read_timeout: UPSTREAM_READ_TIMEOUT,
        },
        policy,
    )
    .await
    {
        Ok(resp) => resp,
        Err(_) => {
            let _ =
                write_simple_error(&mut socket, StatusCode::BAD_GATEWAY, "Bad Gateway", None).await;
            return;
        }
    };

    let mut upstream = outbound.response;
    let status = upstream.status();

    if status == StatusCode::RANGE_NOT_SATISFIABLE {
        let extra = upstream
            .headers()
            .get(CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(sanitize_content_range)
            .map(|cr| format!("Content-Range: {cr}\r\nAccept-Ranges: bytes\r\n"));
        let _ = write_simple_error(
            &mut socket,
            StatusCode::RANGE_NOT_SATISFIABLE,
            "Range Not Satisfiable",
            extra.as_deref(),
        )
        .await;
        return;
    }

    if status != StatusCode::OK && status != StatusCode::PARTIAL_CONTENT {
        let _ = write_simple_error(&mut socket, StatusCode::BAD_GATEWAY, "Bad Gateway", None).await;
        return;
    }

    let raw_content_type = upstream
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok());
    let Some(safe_content_type) = resolve_safe_media_content_type(raw_content_type) else {
        let _ = write_simple_error(&mut socket, StatusCode::BAD_GATEWAY, "Bad Gateway", None).await;
        return;
    };

    let content_range = if status == StatusCode::PARTIAL_CONTENT {
        upstream
            .headers()
            .get(CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(sanitize_content_range)
    } else {
        None
    };

    let content_length = upstream
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok());

    let use_chunked = parsed.method == Method::GET && content_length.is_none();
    let reason = status.canonical_reason().unwrap_or("OK");
    let mut header_block = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nAccept-Ranges: bytes\r\nX-Content-Type-Options: nosniff\r\nCache-Control: no-store\r\nConnection: close\r\n",
        status.as_u16(),
        reason,
        safe_content_type
    );
    if let Some(cr) = content_range {
        header_block.push_str(&format!("Content-Range: {cr}\r\n"));
    }
    if let Some(len) = content_length {
        header_block.push_str(&format!("Content-Length: {len}\r\n"));
    } else if use_chunked {
        header_block.push_str("Transfer-Encoding: chunked\r\n");
    }
    header_block.push_str("\r\n");

    if socket.write_all(header_block.as_bytes()).await.is_err() {
        return;
    }

    if parsed.method == Method::HEAD {
        let _ = socket.flush().await;
        return;
    }

    loop {
        match upstream.chunk().await {
            Ok(Some(chunk)) => {
                if chunk.is_empty() {
                    continue;
                }
                if use_chunked {
                    let prefix = format!("{:x}\r\n", chunk.len());
                    if socket.write_all(prefix.as_bytes()).await.is_err()
                        || socket.write_all(&chunk).await.is_err()
                        || socket.write_all(b"\r\n").await.is_err()
                    {
                        return;
                    }
                } else if socket.write_all(&chunk).await.is_err() {
                    return;
                }
            }
            Ok(None) => break,
            Err(_) => return,
        }
    }

    if use_chunked {
        let _ = socket.write_all(b"0\r\n\r\n").await;
    }
    let _ = socket.flush().await;
}

async fn read_request_headers(socket: &mut TcpStream) -> Result<Option<Vec<u8>>, StatusCode> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];

    let read_fut = async {
        loop {
            let n = socket
                .read(&mut chunk)
                .await
                .map_err(|_| StatusCode::BAD_REQUEST)?;
            if n == 0 {
                if buf.is_empty() {
                    return Ok(None);
                }
                return Err(StatusCode::BAD_REQUEST);
            }
            buf.extend_from_slice(&chunk[..n]);
            if let Some(end) = find_header_end(&buf) {
                buf.truncate(end);
                return Ok(Some(buf));
            }
            if buf.len() > MAX_HEADER_BYTES {
                return Err(StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE);
            }
        }
    };

    tokio::time::timeout(HEADER_READ_TIMEOUT, read_fut)
        .await
        .map_err(|_| StatusCode::REQUEST_TIMEOUT)?
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|pos| pos + 4)
}

fn parse_http_request(raw: &[u8], bound_port: u16) -> Result<ParsedRequest, ParseError> {
    let text = std::str::from_utf8(raw).map_err(|_| ParseError::BadRequest)?;
    let mut lines = text.split("\r\n");
    let request_line = lines.next().ok_or(ParseError::Empty)?;
    if request_line.is_empty() {
        return Err(ParseError::Empty);
    }

    let mut parts = request_line.split(' ');
    let method_str = parts.next().ok_or(ParseError::BadRequest)?;
    let target = parts.next().ok_or(ParseError::BadRequest)?;
    let version = parts.next().ok_or(ParseError::BadRequest)?;
    if parts.next().is_some() || !version.starts_with("HTTP/1.") {
        return Err(ParseError::BadRequest);
    }

    let method = match method_str {
        "GET" => Method::GET,
        "HEAD" => Method::HEAD,
        _ => return Err(ParseError::MethodNotAllowed),
    };

    let mut host_header: Option<&str> = None;
    let mut range_header: Option<String> = None;
    for line in lines {
        if line.is_empty() {
            break;
        }
        let Some((name, value)) = line.split_once(':') else {
            return Err(ParseError::BadRequest);
        };
        let name = name.trim();
        let value = value.trim();
        if name.eq_ignore_ascii_case("host") {
            if host_header.is_some() {
                return Err(ParseError::Forbidden);
            }
            host_header = Some(value);
        } else if name.eq_ignore_ascii_case("range") {
            if range_header.is_some() {
                return Err(ParseError::BadRequest);
            }
            let validated = validate_single_range(value).ok_or(ParseError::BadRequest)?;
            range_header = Some(validated);
        }
    }

    let expected_host = format!("127.0.0.1:{bound_port}");
    match host_header {
        Some(host) if host.eq_ignore_ascii_case(&expected_host) => {}
        _ => return Err(ParseError::Forbidden),
    }

    let Some(stream_id) = target.strip_prefix("/stream/") else {
        return Err(ParseError::NotFound);
    };
    if stream_id.is_empty()
        || stream_id.contains('/')
        || stream_id.contains('?')
        || stream_id.contains('#')
        || Uuid::parse_str(stream_id).is_err()
    {
        return Err(ParseError::NotFound);
    }

    Ok(ParsedRequest {
        method,
        stream_id: stream_id.to_string(),
        range: range_header,
    })
}

fn validate_single_range(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let spec = trimmed.strip_prefix("bytes=")?;
    if spec.is_empty()
        || spec.contains(',')
        || spec
            .bytes()
            .any(|b| b == b'\r' || b == b'\n' || b.is_ascii_whitespace())
    {
        return None;
    }
    let (start_str, end_str) = spec.split_once('-')?;
    match (start_str.is_empty(), end_str.is_empty()) {
        (true, true) => None,
        (false, true) => {
            if !start_str.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            start_str.parse::<u64>().ok()?;
            Some(format!("bytes={start_str}-"))
        }
        (true, false) => {
            if !end_str.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let suffix = end_str.parse::<u64>().ok()?;
            if suffix == 0 {
                return None;
            }
            Some(format!("bytes=-{end_str}"))
        }
        (false, false) => {
            if !start_str.bytes().all(|b| b.is_ascii_digit())
                || !end_str.bytes().all(|b| b.is_ascii_digit())
            {
                return None;
            }
            let start = start_str.parse::<u64>().ok()?;
            let end = end_str.parse::<u64>().ok()?;
            if start > end {
                return None;
            }
            Some(format!("bytes={start_str}-{end_str}"))
        }
    }
}

fn resolve_safe_media_content_type(raw: Option<&str>) -> Option<String> {
    let Some(raw) = raw else {
        return Some("video/mp4".to_string());
    };
    let essence = raw
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    if essence.is_empty() {
        return Some("video/mp4".to_string());
    }
    if !essence
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'.' | b'+' | b'_'))
    {
        return None;
    }
    if essence.starts_with("video/")
        || essence.starts_with("audio/")
        || essence == "application/octet-stream"
        || essence == "binary/octet-stream"
    {
        Some(essence)
    } else {
        None
    }
}

fn sanitize_content_range(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || !trimmed.starts_with("bytes ")
        || trimmed.bytes().any(|b| !b.is_ascii_graphic() && b != b' ')
    {
        return None;
    }
    Some(trimmed.to_string())
}

async fn write_simple_error(
    socket: &mut TcpStream,
    status: StatusCode,
    reason: &str,
    extra_headers: Option<&str>,
) -> std::io::Result<()> {
    let extra = extra_headers.unwrap_or_default();
    let resp = format!(
        "HTTP/1.1 {} {}\r\n{}Content-Length: 0\r\nX-Content-Type-Options: nosniff\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        status.as_u16(),
        reason,
        extra
    );
    socket.write_all(resp.as_bytes()).await?;
    socket.flush().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::outbound::{SchemePolicy, TargetPolicy};

    fn test_policy() -> OutboundPolicy {
        OutboundPolicy {
            schemes: SchemePolicy::HttpAndHttps,
            target: TargetPolicy::AllowLoopbackForTests,
        }
    }

    async fn send_raw_http(port: u16, raw_request: &str) -> Vec<u8> {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        stream.write_all(raw_request.as_bytes()).await.unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.unwrap();
        response
    }

    fn split_http_response(raw: &[u8]) -> (String, Vec<u8>) {
        let end = find_header_end(raw).expect("valid HTTP response headers");
        let headers = String::from_utf8_lossy(&raw[..end]).into_owned();
        let body = raw[end..].to_vec();
        (headers, body)
    }

    #[tokio::test]
    async fn rejects_non_https_credentials_and_private_or_metadata_targets_at_registration() {
        let service = PreviewProxyService::new();

        for bad in [
            "http://v95-aw-web.douyinvod.com/video.mp4",
            "file:///etc/passwd",
            "https://user:pass@v95-aw-web.douyinvod.com/video.mp4",
            "https://localhost/video.mp4",
            "https://demo.local/video.mp4",
            "https://127.0.0.1/video.mp4",
            "https://169.254.169.254/latest/meta-data/",
            "https://10.0.0.1/internal.mp4",
            "https://[::1]/loopback.mp4",
        ] {
            let err = service
                .create_stream(PreviewStreamRequest {
                    url: bad.to_string(),
                    platform: Some("douyin".into()),
                })
                .await
                .unwrap_err();
            assert!(
                matches!(
                    err.code.as_str(),
                    "PREVIEW_INVALID_URL" | "PREVIEW_TARGET_DENIED"
                ),
                "unexpected error for {bad}: {err:?}"
            );
        }
    }

    #[tokio::test]
    async fn streams_range_206_head_redirects_referer_and_chunked_responses() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_addr = listener.local_addr().unwrap();
        let payload = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";

        let server = tokio::spawn(async move {
            for _ in 0..4 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut req_buf = [0u8; 4096];
                let n = stream.read(&mut req_buf).await.unwrap();
                let req = String::from_utf8_lossy(&req_buf[..n]);
                let lower = req.to_ascii_lowercase();

                if req.starts_with("GET /redirect ") {
                    assert!(lower.contains("referer: https://www.douyin.com/"));
                    let resp = format!(
                        "HTTP/1.1 302 Found\r\nLocation: http://{upstream_addr}/media\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                    stream.write_all(resp.as_bytes()).await.unwrap();
                } else if req.starts_with("GET /media ") {
                    assert!(lower.contains("referer: https://www.douyin.com/"));
                    assert!(lower.contains("range: bytes=4-15"));
                    let slice = &payload[4..=15];
                    let resp = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Type: video/mp4; codecs=\"avc1\"\r\nContent-Range: bytes 4-15/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        payload.len(),
                        slice.len()
                    );
                    stream.write_all(resp.as_bytes()).await.unwrap();
                    stream.write_all(slice).await.unwrap();
                } else if req.starts_with("HEAD /bili ") {
                    assert!(lower.contains("referer: https://www.bilibili.com/"));
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        payload.len()
                    );
                    stream.write_all(resp.as_bytes()).await.unwrap();
                } else if req.starts_with("GET /chunked ") {
                    assert!(lower.contains("referer: https://www.xiaohongshu.com/"));
                    let resp = "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n5\r\nHELLO\r\n6\r\n_WORLD\r\n0\r\n\r\n";
                    stream.write_all(resp.as_bytes()).await.unwrap();
                }
            }
        });

        let proxy = PreviewProxyService::with_config(test_policy(), 8, 16, Duration::from_secs(60));

        // 1. Redirect + Douyin Referer + Range 206
        let douyin_handle = proxy
            .create_stream(PreviewStreamRequest {
                url: format!("http://{upstream_addr}/redirect"),
                platform: Some("douyin".into()),
            })
            .await
            .unwrap();
        let parsed = Url::parse(&douyin_handle.stream_url).unwrap();
        let port = parsed.port().unwrap();
        let raw = send_raw_http(
            port,
            &format!(
                "GET {} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nRange: bytes=4-15\r\n\r\n",
                parsed.path(),
                port
            ),
        )
        .await;
        let (headers, body) = split_http_response(&raw);
        assert!(
            headers.starts_with("HTTP/1.1 206 Partial Content\r\n"),
            "{headers}"
        );
        assert!(headers.contains("Content-Type: video/mp4\r\n"), "{headers}");
        assert!(headers.contains("Accept-Ranges: bytes\r\n"), "{headers}");
        assert!(
            headers.contains(&format!("Content-Range: bytes 4-15/{}\r\n", payload.len())),
            "{headers}"
        );
        assert!(
            headers.contains("X-Content-Type-Options: nosniff\r\n"),
            "{headers}"
        );
        assert_eq!(body, &payload[4..=15]);

        // 2. HEAD + Bilibili Referer
        let bili_handle = proxy
            .create_stream(PreviewStreamRequest {
                url: format!("http://{upstream_addr}/bili"),
                platform: Some("bilibili".into()),
            })
            .await
            .unwrap();
        let bili_parsed = Url::parse(&bili_handle.stream_url).unwrap();
        let raw_head = send_raw_http(
            port,
            &format!(
                "HEAD {} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n",
                bili_parsed.path(),
                port
            ),
        )
        .await;
        let (head_headers, head_body) = split_http_response(&raw_head);
        assert!(
            head_headers.starts_with("HTTP/1.1 200 OK\r\n"),
            "{head_headers}"
        );
        assert!(
            head_headers.contains(&format!("Content-Length: {}\r\n", payload.len())),
            "{head_headers}"
        );
        assert!(head_body.is_empty());

        // 3. Chunked response without Content-Length + XHS Referer
        let xhs_handle = proxy
            .create_stream(PreviewStreamRequest {
                url: format!("http://{upstream_addr}/chunked"),
                platform: Some("xhs".into()),
            })
            .await
            .unwrap();
        let xhs_parsed = Url::parse(&xhs_handle.stream_url).unwrap();
        let raw_chunked = send_raw_http(
            port,
            &format!(
                "GET {} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n",
                xhs_parsed.path(),
                port
            ),
        )
        .await;
        let (chunk_headers, chunk_body) = split_http_response(&raw_chunked);
        assert!(
            chunk_headers.starts_with("HTTP/1.1 200 OK\r\n"),
            "{chunk_headers}"
        );
        assert!(
            chunk_headers.contains("Transfer-Encoding: chunked\r\n"),
            "{chunk_headers}"
        );
        let body_str = String::from_utf8_lossy(&chunk_body);
        assert!(
            body_str.contains("HELLO") && body_str.contains("_WORLD"),
            "{body_str}"
        );
        assert!(body_str.ends_with("0\r\n\r\n"), "{body_str}");

        server.await.unwrap();
    }

    #[tokio::test]
    async fn enforces_security_guards_status_codes_and_eviction() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut req_buf = [0u8; 2048];
                let n = stream.read(&mut req_buf).await.unwrap();
                let req = String::from_utf8_lossy(&req_buf[..n]);
                if req.starts_with("GET /html ") {
                    let body = b"<html><script>alert(1)</script></html>";
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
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

        let proxy = PreviewProxyService::with_config(test_policy(), 2, 16, Duration::from_secs(60));
        let html_handle = proxy
            .create_stream(PreviewStreamRequest {
                url: format!("http://{upstream_addr}/html"),
                platform: None,
            })
            .await
            .unwrap();
        let forbidden_handle = proxy
            .create_stream(PreviewStreamRequest {
                url: format!("http://{upstream_addr}/forbidden"),
                platform: None,
            })
            .await
            .unwrap();
        let parsed = Url::parse(&html_handle.stream_url).unwrap();
        let port = parsed.port().unwrap();

        // Unknown token -> 404
        let unknown_id = Uuid::new_v4();
        let resp_404 = send_raw_http(
            port,
            &format!("GET /stream/{unknown_id} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"),
        )
        .await;
        assert!(String::from_utf8_lossy(&resp_404).starts_with("HTTP/1.1 404 Not Found\r\n"));

        // Non-GET/HEAD -> 405
        let resp_405 = send_raw_http(
            port,
            &format!(
                "POST {} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n",
                parsed.path()
            ),
        )
        .await;
        assert!(
            String::from_utf8_lossy(&resp_405).starts_with("HTTP/1.1 405 Method Not Allowed\r\n")
        );

        // DNS rebinding Host -> 403
        let resp_403 = send_raw_http(
            port,
            &format!(
                "GET {} HTTP/1.1\r\nHost: evil.example:{port}\r\n\r\n",
                parsed.path()
            ),
        )
        .await;
        assert!(String::from_utf8_lossy(&resp_403).starts_with("HTTP/1.1 403 Forbidden\r\n"));

        // Malformed / multi-range Range header -> 400
        let resp_400 = send_raw_http(
            port,
            &format!(
                "GET {} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nRange: bytes=0-10, 20-30\r\n\r\n",
                parsed.path()
            ),
        )
        .await;
        assert!(String::from_utf8_lossy(&resp_400).starts_with("HTTP/1.1 400 Bad Request\r\n"));

        // Upstream text/html -> 502 (never serves HTML)
        let resp_html = send_raw_http(
            port,
            &format!(
                "GET {} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n",
                parsed.path()
            ),
        )
        .await;
        assert!(String::from_utf8_lossy(&resp_html).starts_with("HTTP/1.1 502 Bad Gateway\r\n"));

        // Upstream 403 -> 502
        let forbidden_parsed = Url::parse(&forbidden_handle.stream_url).unwrap();
        let resp_up403 = send_raw_http(
            port,
            &format!(
                "GET {} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n",
                forbidden_parsed.path()
            ),
        )
        .await;
        assert!(String::from_utf8_lossy(&resp_up403).starts_with("HTTP/1.1 502 Bad Gateway\r\n"));

        // Capacity eviction (max_streams = 2): registering a 3rd evicts the oldest (html_handle)
        let third_handle = proxy
            .create_stream(PreviewStreamRequest {
                url: format!("http://{upstream_addr}/third"),
                platform: None,
            })
            .await
            .unwrap();
        let resp_evicted = send_raw_http(
            port,
            &format!(
                "GET {} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n",
                parsed.path()
            ),
        )
        .await;
        assert!(String::from_utf8_lossy(&resp_evicted).starts_with("HTTP/1.1 404 Not Found\r\n"));

        // Explicit release revokes immediately
        proxy.release_stream(&third_handle.stream_id).await.unwrap();
        let third_parsed = Url::parse(&third_handle.stream_url).unwrap();
        let resp_released = send_raw_http(
            port,
            &format!(
                "GET {} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n",
                third_parsed.path()
            ),
        )
        .await;
        assert!(String::from_utf8_lossy(&resp_released).starts_with("HTTP/1.1 404 Not Found\r\n"));

        server.await.unwrap();
    }

    #[tokio::test]
    async fn expires_registered_streams_after_ttl() {
        let proxy =
            PreviewProxyService::with_config(test_policy(), 4, 16, Duration::from_millis(40));
        let handle = proxy
            .create_stream(PreviewStreamRequest {
                url: "http://127.0.0.1:9/unused".into(),
                platform: None,
            })
            .await
            .unwrap();
        let parsed = Url::parse(&handle.stream_url).unwrap();
        let port = parsed.port().unwrap();

        tokio::time::sleep(Duration::from_millis(70)).await;
        let resp = send_raw_http(
            port,
            &format!(
                "GET {} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n",
                parsed.path()
            ),
        )
        .await;
        assert!(String::from_utf8_lossy(&resp).starts_with("HTTP/1.1 404 Not Found\r\n"));
    }

    #[test]
    fn validates_single_range_and_safe_media_mime_strictly() {
        assert_eq!(validate_single_range("bytes=0-"), Some("bytes=0-".into()));
        assert_eq!(
            validate_single_range("bytes=0-1023"),
            Some("bytes=0-1023".into())
        );
        assert_eq!(
            validate_single_range("bytes=-512"),
            Some("bytes=-512".into())
        );
        assert_eq!(validate_single_range("bytes=10-5"), None);
        assert_eq!(validate_single_range("bytes=-0"), None);
        assert_eq!(validate_single_range("bytes=0-1,2-3"), None);
        assert_eq!(validate_single_range("items=0-1"), None);
        assert_eq!(validate_single_range("bytes=0-1\r\nX-Evil: 1"), None);

        assert_eq!(
            resolve_safe_media_content_type(None),
            Some("video/mp4".into())
        );
        assert_eq!(
            resolve_safe_media_content_type(Some("video/mp4; charset=binary")),
            Some("video/mp4".into())
        );
        assert_eq!(
            resolve_safe_media_content_type(Some("audio/mpeg")),
            Some("audio/mpeg".into())
        );
        assert_eq!(
            resolve_safe_media_content_type(Some("application/octet-stream")),
            Some("application/octet-stream".into())
        );
        assert_eq!(resolve_safe_media_content_type(Some("text/html")), None);
        assert_eq!(resolve_safe_media_content_type(Some("image/svg+xml")), None);
        assert_eq!(
            resolve_safe_media_content_type(Some("application/javascript")),
            None
        );
    }

    #[tokio::test]
    async fn handles_concurrent_once_cell_init_registry_contention_and_semaphore_saturation() {
        use tokio::sync::Notify;

        // 1. Concurrent create_stream racing on OnceCell must share one bound port
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_addr = listener.local_addr().unwrap();
        let release_slow = Arc::new(Notify::new());
        let slow_entered = Arc::new(tokio::sync::Barrier::new(3));
        let release_slow_server = Arc::clone(&release_slow);
        let slow_entered_server = Arc::clone(&slow_entered);

        let server = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let release_slow_conn = Arc::clone(&release_slow_server);
                let slow_entered_conn = Arc::clone(&slow_entered_server);
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    let req = String::from_utf8_lossy(&buf[..n]);
                    if req.starts_with("GET /slow ") {
                        slow_entered_conn.wait().await;
                        release_slow_conn.notified().await;
                    }
                    let resp = "HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK";
                    let _ = stream.write_all(resp.as_bytes()).await;
                });
            }
        });

        let proxy = Arc::new(PreviewProxyService::with_config(
            test_policy(),
            16,
            2,
            Duration::from_secs(60),
        ));

        let mut init_tasks = Vec::new();
        for idx in 0..8 {
            let svc = Arc::clone(&proxy);
            let url = format!("http://{upstream_addr}/fast/{idx}");
            init_tasks.push(tokio::spawn(async move {
                svc.create_stream(PreviewStreamRequest {
                    url,
                    platform: None,
                })
                .await
                .unwrap()
            }));
        }
        let mut handles = Vec::new();
        for task in init_tasks {
            handles.push(task.await.unwrap());
        }
        let ports: std::collections::HashSet<u16> = handles
            .iter()
            .map(|h| Url::parse(&h.stream_url).unwrap().port().unwrap())
            .collect();
        assert_eq!(
            ports.len(),
            1,
            "all concurrent create_stream calls must share one port"
        );
        let port = *ports.iter().next().unwrap();

        // 2. Concurrent register / release / HTTP GET racing on Mutex<StreamRegistry>
        let mut race_tasks = Vec::new();
        for handle in handles.iter().take(4).cloned() {
            let svc = Arc::clone(&proxy);
            race_tasks.push(tokio::spawn(async move {
                let parsed = Url::parse(&handle.stream_url).unwrap();
                let resp = send_raw_http(
                    port,
                    &format!(
                        "GET {} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n",
                        parsed.path()
                    ),
                )
                .await;
                let text = String::from_utf8_lossy(&resp);
                assert!(
                    text.starts_with("HTTP/1.1 200 OK\r\n")
                        || text.starts_with("HTTP/1.1 404 Not Found\r\n")
                        || text.starts_with("HTTP/1.1 503 Service Unavailable\r\n"),
                    "unexpected concurrent response: {text}"
                );
                let _ = svc.release_stream(&handle.stream_id).await;
            }));
        }
        for handle in handles.iter().take(2).cloned() {
            let svc = Arc::clone(&proxy);
            race_tasks.push(tokio::spawn(async move {
                svc.release_stream(&handle.stream_id).await.unwrap();
            }));
        }
        for task in race_tasks {
            task.await.unwrap();
        }

        // 3. Saturate Semaphore (max_connections = 2): 3rd connection gets 503, then recovers
        let slow_handle = proxy
            .create_stream(PreviewStreamRequest {
                url: format!("http://{upstream_addr}/slow"),
                platform: None,
            })
            .await
            .unwrap();
        let slow_path = Url::parse(&slow_handle.stream_url)
            .unwrap()
            .path()
            .to_string();

        let p1 = slow_path.clone();
        let slow1 = tokio::spawn(async move {
            send_raw_http(
                port,
                &format!("GET {p1} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"),
            )
            .await
        });
        let p2 = slow_path.clone();
        let slow2 = tokio::spawn(async move {
            send_raw_http(
                port,
                &format!("GET {p2} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"),
            )
            .await
        });

        // Wait until both slow connections have entered the upstream handler (holding both permits)
        slow_entered.wait().await;

        let saturated_resp = send_raw_http(
            port,
            &format!("GET {slow_path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"),
        )
        .await;
        assert!(
            String::from_utf8_lossy(&saturated_resp)
                .starts_with("HTTP/1.1 503 Service Unavailable\r\n"),
            "expected 503 when connection semaphore is saturated"
        );

        release_slow.notify_waiters();
        let r1 = slow1.await.unwrap();
        let r2 = slow2.await.unwrap();
        assert!(String::from_utf8_lossy(&r1).starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(String::from_utf8_lossy(&r2).starts_with("HTTP/1.1 200 OK\r\n"));

        // After permits are released, a new fast request succeeds with 200 OK
        let fast_handle = proxy
            .create_stream(PreviewStreamRequest {
                url: format!("http://{upstream_addr}/fast/recovered"),
                platform: None,
            })
            .await
            .unwrap();
        let fast_path = Url::parse(&fast_handle.stream_url)
            .unwrap()
            .path()
            .to_string();
        let recovered_resp = send_raw_http(
            port,
            &format!("GET {fast_path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"),
        )
        .await;
        assert!(
            String::from_utf8_lossy(&recovered_resp).starts_with("HTTP/1.1 200 OK\r\n"),
            "expected recovery after semaphore permits released"
        );

        server.abort();
    }
}
