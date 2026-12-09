mod webview;

use std::{path::PathBuf, time::Duration};

use atvideo_service::{
    download_files, is_allowed_media_extension, DownloadError, DownloadMediaRequest,
    DownloadMediaResult, PreviewProxyError, PreviewProxyService, PreviewStreamHandle,
    PreviewStreamRequest, ServiceSupervisor, ServiceSupervisorError, StandaloneService,
};
use serde_json::Value;
use tauri::{AppHandle, Manager, State};
use webview::{
    policy::{WebviewError, WebviewExtractResult},
    runtime::{
        ExternalWebviewRuntime, WebviewExtractRequest, WebviewSessionOpenRequest,
        WebviewSessionOpenResult,
    },
};

const STARTUP_TIMEOUT: Duration = Duration::from_secs(10);

#[tauri::command]
async fn connect_video_service(
    service: State<'_, StandaloneService>,
) -> Result<(), ServiceSupervisorError> {
    service.connect().await
}

#[tauri::command]
async fn video_service_request(
    service: State<'_, StandaloneService>,
    method: String,
    params: Value,
) -> Result<Value, ServiceSupervisorError> {
    service.request(method, params).await
}

#[tauri::command]
async fn webview_open_session(
    app: AppHandle,
    runtime: State<'_, ExternalWebviewRuntime>,
    request: WebviewSessionOpenRequest,
) -> Result<WebviewSessionOpenResult, WebviewError> {
    runtime.open_session(&app, request).await
}

#[tauri::command]
async fn webview_extract_media(
    app: AppHandle,
    runtime: State<'_, ExternalWebviewRuntime>,
    request: WebviewExtractRequest,
) -> Result<WebviewExtractResult, WebviewError> {
    runtime.extract_media(&app, request).await
}

#[tauri::command]
async fn webview_clear_session(
    app: AppHandle,
    runtime: State<'_, ExternalWebviewRuntime>,
    partition: String,
) -> Result<(), WebviewError> {
    runtime.clear_session(&app, &partition).await
}

#[tauri::command]
async fn download_media_files(
    app: AppHandle,
    request: DownloadMediaRequest,
) -> Result<DownloadMediaResult, DownloadError> {
    let download_dir = app.path().download_dir().map_err(|error| {
        DownloadError::new(
            "DOWNLOAD_DIR_UNAVAILABLE",
            format!("无法定位系统下载目录：{error}"),
        )
    })?;
    download_files(&download_dir, request).await
}

#[tauri::command]
async fn open_downloaded_file(app: AppHandle, path: String) -> Result<(), DownloadError> {
    let download_dir = app.path().download_dir().map_err(|error| {
        DownloadError::new(
            "DOWNLOAD_DIR_UNAVAILABLE",
            format!("无法定位系统下载目录：{error}"),
        )
    })?;
    let target = resolve_downloaded_target(&download_dir, &path, true)?;
    let (program, args) = local_open_command(
        std::env::consts::OS,
        &target.path,
        false,
        target.is_root_dir,
    )?;
    std::process::Command::new(program)
        .args(args)
        .spawn()
        .map(|_| ())
        .map_err(|error| {
            DownloadError::new("DOWNLOAD_OPEN_FAILED", format!("打开文件失败：{error}"))
        })
}

#[tauri::command]
async fn reveal_downloaded_file(app: AppHandle, path: String) -> Result<(), DownloadError> {
    let download_dir = app.path().download_dir().map_err(|error| {
        DownloadError::new(
            "DOWNLOAD_DIR_UNAVAILABLE",
            format!("无法定位系统下载目录：{error}"),
        )
    })?;
    let target = resolve_downloaded_target(&download_dir, &path, false)?;
    let (program, args) =
        local_open_command(std::env::consts::OS, &target.path, true, target.is_root_dir)?;
    std::process::Command::new(program)
        .args(args)
        .spawn()
        .map(|_| ())
        .map_err(|error| {
            DownloadError::new(
                "DOWNLOAD_REVEAL_FAILED",
                format!("打开文件管理器失败：{error}"),
            )
        })
}

#[tauri::command]
async fn create_preview_stream(
    proxy: State<'_, PreviewProxyService>,
    request: PreviewStreamRequest,
) -> Result<PreviewStreamHandle, PreviewProxyError> {
    proxy.create_stream(request).await
}

#[tauri::command]
async fn release_preview_stream(
    proxy: State<'_, PreviewProxyService>,
    stream_id: String,
) -> Result<(), PreviewProxyError> {
    proxy.release_stream(&stream_id).await
}

#[derive(Debug)]
struct ResolvedDownloadTarget {
    path: PathBuf,
    is_root_dir: bool,
}

fn resolve_downloaded_target(
    download_dir: &std::path::Path,
    raw_path: &str,
    require_file: bool,
) -> Result<ResolvedDownloadTarget, DownloadError> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return Err(DownloadError::new("DOWNLOAD_INVALID_PATH", "文件路径为空"));
    }
    let canonical_dir = std::fs::canonicalize(download_dir).map_err(|error| {
        DownloadError::new(
            "DOWNLOAD_DIR_UNAVAILABLE",
            format!("无法访问下载目录：{error}"),
        )
    })?;
    let canonical_target = std::fs::canonicalize(trimmed)
        .map_err(|_| DownloadError::new("DOWNLOAD_FILE_NOT_FOUND", "文件不存在或已被移动"))?;
    if !canonical_target.starts_with(&canonical_dir) {
        return Err(DownloadError::new(
            "DOWNLOAD_PATH_OUTSIDE_DIR",
            "仅允许打开下载目录内的文件",
        ));
    }
    let is_root_dir = canonical_target == canonical_dir;
    if require_file {
        if !canonical_target.is_file() {
            return Err(DownloadError::new(
                "DOWNLOAD_NOT_A_FILE",
                "目标路径不是可打开的文件",
            ));
        }
        let ext = canonical_target
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or_default();
        if !is_allowed_media_extension(ext) {
            return Err(DownloadError::new(
                "DOWNLOAD_DISALLOWED_FILE_TYPE",
                "仅允许直接打开媒体或字幕文件",
            ));
        }
    } else if canonical_target.is_dir() && !is_root_dir {
        return Err(DownloadError::new(
            "DOWNLOAD_INVALID_PATH",
            "仅允许定位下载目录本身或目录内的单个文件",
        ));
    }
    Ok(ResolvedDownloadTarget {
        path: canonical_target,
        is_root_dir,
    })
}

fn strip_windows_verbatim_prefix(raw: &str) -> String {
    if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else if let Some(stripped) = raw.strip_prefix(r"\\?\") {
        stripped.to_string()
    } else {
        raw.to_string()
    }
}

fn local_open_command(
    target_os: &str,
    target: &std::path::Path,
    reveal: bool,
    is_root_dir: bool,
) -> Result<(String, Vec<String>), DownloadError> {
    let target_str = target.to_string_lossy().into_owned();
    match (target_os, reveal) {
        ("macos", false) => Ok(("open".into(), vec![target_str])),
        ("macos", true) => {
            if is_root_dir {
                Ok(("open".into(), vec![target_str]))
            } else {
                Ok(("open".into(), vec!["-R".into(), target_str]))
            }
        }
        ("windows", false) => {
            let win_target = strip_windows_verbatim_prefix(&target_str);
            Ok(("explorer.exe".into(), vec![win_target]))
        }
        ("windows", true) => {
            let win_target = strip_windows_verbatim_prefix(&target_str);
            if is_root_dir {
                Ok(("explorer.exe".into(), vec![win_target]))
            } else {
                Ok(("explorer.exe".into(), vec![format!("/select,{win_target}")]))
            }
        }
        ("linux", false) => Ok(("xdg-open".into(), vec![target_str])),
        ("linux", true) => {
            let folder = if is_root_dir {
                target
            } else {
                target.parent().unwrap_or(target)
            };
            Ok((
                "xdg-open".into(),
                vec![folder.to_string_lossy().into_owned()],
            ))
        }
        _ => Err(DownloadError::new(
            "DOWNLOAD_OPEN_UNSUPPORTED",
            "当前系统不支持此打开操作",
        )),
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_clipboard_manager::init())
        .setup(|app| {
            let data_directory = shared_data_directory(app)?;
            let endpoint_path = data_directory.join("service.endpoint.json");
            let executable = service_executable(app)?;
            let supervisor = ServiceSupervisor::new(
                endpoint_path,
                data_directory,
                executable,
                "atvideo-standalone",
                env!("CARGO_PKG_VERSION"),
                STARTUP_TIMEOUT,
            );
            app.manage(StandaloneService::new(supervisor));
            let webview_sessions_dir = app.path().app_data_dir()?.join("webview-sessions");
            app.manage(ExternalWebviewRuntime::new(webview_sessions_dir));
            app.manage(PreviewProxyService::new());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            connect_video_service,
            video_service_request,
            webview_open_session,
            webview_extract_media,
            webview_clear_session,
            download_media_files,
            open_downloaded_file,
            reveal_downloaded_file,
            create_preview_stream,
            release_preview_stream,
            open_external_url
        ])
        .run(tauri::generate_context!())
        .expect("failed to run AT Video");
}

fn shared_data_directory(app: &tauri::App) -> Result<PathBuf, Box<dyn std::error::Error>> {
    #[cfg(debug_assertions)]
    if let Some(path) = std::env::var_os("ATVIDEO_DATA_DIR") {
        return Ok(PathBuf::from(path));
    }
    let standalone_directory = app.path().app_data_dir()?;
    let application_data_root = standalone_directory
        .parent()
        .ok_or_else(|| std::io::Error::other("standalone app data directory has no parent"))?;
    Ok(application_data_root
        .join("com.attson.attool")
        .join("native-services")
        .join("com.attson.video"))
}

fn service_executable(app: &tauri::App) -> Result<PathBuf, Box<dyn std::error::Error>> {
    #[cfg(debug_assertions)]
    if let Some(path) = std::env::var_os("ATVIDEO_SERVICE_EXECUTABLE") {
        return Ok(PathBuf::from(path));
    }
    let executable_name = if cfg!(windows) {
        "atvideo-service.exe"
    } else {
        "atvideo-service"
    };
    Ok(app.path().resource_dir()?.join(executable_name))
}

#[tauri::command]
async fn open_external_url(url: String) -> Result<(), String> {
    let (program, args) = external_url_command(std::env::consts::OS, &url)?;
    std::process::Command::new(program)
        .args(args)
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("打开链接失败：{error}"))
}

fn external_url_command(target_os: &str, raw_url: &str) -> Result<(String, Vec<String>), String> {
    let url = url::Url::parse(raw_url).map_err(|_| "链接格式无效".to_string())?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("仅支持不含凭证的 http/https 链接".to_string());
    }
    let url = url.to_string();
    match target_os {
        "macos" => Ok(("open".to_string(), vec![url])),
        "windows" => Ok((
            "rundll32.exe".to_string(),
            vec!["url.dll,FileProtocolHandler".to_string(), url],
        )),
        "linux" => Ok(("xdg-open".to_string(), vec![url])),
        _ => Err("当前系统不支持打开外部链接".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        external_url_command, local_open_command, resolve_downloaded_target,
        strip_windows_verbatim_prefix,
    };
    use std::fs;

    #[test]
    fn external_opener_accepts_only_credential_free_http_urls() {
        assert_eq!(
            external_url_command("linux", "https://example.com/watch").unwrap(),
            (
                "xdg-open".to_string(),
                vec!["https://example.com/watch".to_string()]
            )
        );
        assert!(external_url_command("linux", "file:///etc/passwd").is_err());
        assert!(external_url_command("linux", "https://user:secret@example.com").is_err());
    }

    #[test]
    fn resolve_downloaded_target_allows_only_paths_inside_download_dir() {
        let root = std::env::temp_dir().join(format!("atvideo-open-test-{}", uuid::Uuid::new_v4()));
        let downloads = root.join("Downloads");
        let outside = root.join("outside.mp4");
        fs::create_dir_all(&downloads).unwrap();
        let inside = downloads.join("clip.mp4");
        fs::write(&inside, b"video").unwrap();
        fs::write(&outside, b"secret").unwrap();

        assert_eq!(
            resolve_downloaded_target(&downloads, inside.to_str().unwrap(), true)
                .unwrap()
                .path,
            fs::canonicalize(&inside).unwrap()
        );
        assert!(resolve_downloaded_target(&downloads, downloads.to_str().unwrap(), true).is_err());
        let root_resolved =
            resolve_downloaded_target(&downloads, downloads.to_str().unwrap(), false).unwrap();
        assert_eq!(root_resolved.path, fs::canonicalize(&downloads).unwrap());
        assert!(root_resolved.is_root_dir);
        let app_bundle = downloads.join("Evil.app");
        fs::create_dir_all(&app_bundle).unwrap();
        assert_eq!(
            resolve_downloaded_target(&downloads, app_bundle.to_str().unwrap(), false)
                .unwrap_err()
                .code,
            "DOWNLOAD_INVALID_PATH"
        );
        assert!(resolve_downloaded_target(&downloads, outside.to_str().unwrap(), true).is_err());
        let traversal = downloads.join("..").join("outside.mp4");
        assert!(resolve_downloaded_target(&downloads, traversal.to_str().unwrap(), true).is_err());

        #[cfg(unix)]
        {
            let link = downloads.join("escape.mp4");
            std::os::unix::fs::symlink(&outside, &link).unwrap();
            assert!(resolve_downloaded_target(&downloads, link.to_str().unwrap(), true).is_err());
        }

        let script_in_downloads = downloads.join("evil.sh");
        fs::write(&script_in_downloads, b"#!/bin/sh").unwrap();
        let err =
            resolve_downloaded_target(&downloads, script_in_downloads.to_str().unwrap(), true)
                .unwrap_err();
        assert_eq!(err.code, "DOWNLOAD_DISALLOWED_FILE_TYPE");
        assert_eq!(
            resolve_downloaded_target(&downloads, script_in_downloads.to_str().unwrap(), false)
                .unwrap()
                .path,
            fs::canonicalize(&script_in_downloads).unwrap()
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn builds_platform_commands_for_open_and_reveal() {
        let root = std::env::temp_dir().join(format!("atvideo-cmd-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let file = root.join("demo.mp4");
        fs::write(&file, b"mp4").unwrap();

        assert_eq!(
            local_open_command("linux", &file, false, false).unwrap(),
            ("xdg-open".into(), vec![file.to_string_lossy().into_owned()])
        );
        assert_eq!(
            local_open_command("linux", &file, true, false).unwrap(),
            ("xdg-open".into(), vec![root.to_string_lossy().into_owned()])
        );
        assert_eq!(
            local_open_command("macos", &file, true, false).unwrap(),
            (
                "open".into(),
                vec!["-R".into(), file.to_string_lossy().into_owned()]
            )
        );
        assert_eq!(
            local_open_command("windows", &file, true, false).unwrap(),
            (
                "explorer.exe".into(),
                vec![format!("/select,{}", file.to_string_lossy())]
            )
        );
        assert_eq!(
            strip_windows_verbatim_prefix(r"\\?\C:\Users\Alice\Downloads\demo.mp4"),
            r"C:\Users\Alice\Downloads\demo.mp4"
        );
        assert_eq!(
            strip_windows_verbatim_prefix(r"\\?\UNC\server\share\demo.mp4"),
            r"\\server\share\demo.mp4"
        );
        assert_eq!(
            local_open_command(
                "windows",
                std::path::Path::new(r"\\?\C:\Users\Alice\Downloads\demo.mp4"),
                true,
                false
            )
            .unwrap(),
            (
                "explorer.exe".into(),
                vec![r"/select,C:\Users\Alice\Downloads\demo.mp4".into()]
            )
        );

        let _ = fs::remove_dir_all(&root);
    }
}
