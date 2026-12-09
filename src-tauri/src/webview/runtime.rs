use std::{
    collections::{BTreeMap, HashMap},
    fs,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex as StdMutex,
    },
    time::Duration,
};

use serde::{Deserialize, Serialize};
use tauri::{
    webview::{NewWindowResponse, PageLoadEvent},
    AppHandle, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent,
};
use tokio::sync::{oneshot, Mutex as AsyncMutex};
use url::Url;
use uuid::Uuid;

use super::{
    policy::{
        clamp_timeout_ms, classify_session_outcome, parse_bridge_title, validate_entry_url,
        validate_expected_cookies, validate_navigation_url, validate_partition,
        validate_profile_partition, SessionStatus, WebviewError, WebviewExtractResult,
    },
    profiles::{WebviewExtractProfile, WebviewPartition},
};

const COOKIE_POLL_INTERVAL: Duration = Duration::from_millis(600);
const DEFAULT_LOGIN_TITLE: &str = "站点登录（完成后关闭窗口自动重试）";

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WebviewSessionOpenRequest {
    pub partition: String,
    pub url: String,
    pub title: Option<String>,
    #[serde(default)]
    pub expected_cookies: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WebviewSessionOpenResult {
    pub status: SessionStatus,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WebviewExtractRequest {
    pub partition: String,
    pub url: String,
    pub profile: WebviewExtractProfile,
    pub timeout_ms: Option<u64>,
}

#[derive(Default)]
struct PartitionCoordinator {
    op_lock: Arc<AsyncMutex<()>>,
    active_extract_label: StdMutex<Option<String>>,
}

pub struct ExternalWebviewRuntime {
    sessions_root: PathBuf,
    partitions: StdMutex<HashMap<WebviewPartition, Arc<PartitionCoordinator>>>,
}

impl ExternalWebviewRuntime {
    pub fn new(sessions_root: PathBuf) -> Self {
        Self {
            sessions_root,
            partitions: StdMutex::new(HashMap::new()),
        }
    }

    pub fn session_directory(&self, partition: WebviewPartition) -> PathBuf {
        self.sessions_root.join(partition.as_str())
    }

    fn coordinator(&self, partition: WebviewPartition) -> Arc<PartitionCoordinator> {
        let mut map = self
            .partitions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.entry(partition)
            .or_insert_with(|| Arc::new(PartitionCoordinator::default()))
            .clone()
    }

    fn cancel_active_extract(&self, app: &AppHandle, coordinator: &PartitionCoordinator) {
        let label = coordinator
            .active_extract_label
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(label) = label {
            if let Some(window) = app.get_webview_window(&label) {
                let _ = window.destroy();
            }
        }
    }

    pub async fn open_session(
        &self,
        app: &AppHandle,
        request: WebviewSessionOpenRequest,
    ) -> Result<WebviewSessionOpenResult, WebviewError> {
        let partition = validate_partition(&request.partition)?;
        let entry_url = validate_entry_url(partition, &request.url)?;
        let expected_cookies = validate_expected_cookies(&request.expected_cookies)?;

        let coordinator = self.coordinator(partition);
        self.cancel_active_extract(app, &coordinator);
        let _guard = coordinator.op_lock.lock().await;

        let session_dir = self.session_directory(partition);
        ensure_directory(&session_dir)?;

        let label = format!(
            "wv-session-{}-{}",
            partition.as_str(),
            Uuid::new_v4().simple()
        );
        let title = request
            .title
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .unwrap_or(DEFAULT_LOGIN_TITLE)
            .to_string();

        let initial_load_done = Arc::new(AtomicBool::new(false));
        let initial_load_flag = initial_load_done.clone();

        let window =
            WebviewWindowBuilder::new(app, &label, WebviewUrl::External(entry_url.clone()))
                .title(&title)
                .inner_size(1080.0, 760.0)
                .center()
                .visible(true)
                .data_directory(session_dir)
                .on_navigation(move |url| validate_navigation_url(partition, url))
                .on_new_window(|_, _| NewWindowResponse::Deny)
                .on_page_load(move |_window, payload| {
                    if matches!(payload.event(), PageLoadEvent::Finished) {
                        initial_load_flag.store(true, Ordering::SeqCst);
                    }
                })
                .build()
                .map_err(|error| {
                    WebviewError::new("WEBVIEW_OPEN_FAILED", format!("无法打开登录窗口：{error}"))
                })?;

        let mut before_cookies = snapshot_cookies_async(window.clone(), entry_url.clone()).await;
        let mut baseline_settled = !before_cookies.is_empty();
        let latest_cookies = Arc::new(StdMutex::new(before_cookies.clone()));

        let (close_tx, mut close_rx) = oneshot::channel::<()>();
        let close_tx = Arc::new(StdMutex::new(Some(close_tx)));
        let close_tx_event = close_tx.clone();
        window.on_window_event(move |event| {
            if matches!(
                event,
                WindowEvent::CloseRequested { .. } | WindowEvent::Destroyed
            ) {
                if let Some(tx) = close_tx_event
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .take()
                {
                    let _ = tx.send(());
                }
            }
        });

        let mut auto_authenticated = false;
        loop {
            tokio::select! {
                _ = &mut close_rx => {
                    if let Ok(final_snapshot) = tokio::time::timeout(
                        Duration::from_millis(400),
                        snapshot_cookies_async(window.clone(), entry_url.clone())
                    ).await {
                        if !final_snapshot.is_empty() {
                            *latest_cookies
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner()) = final_snapshot;
                        }
                    }
                    break;
                }
                _ = tokio::time::sleep(COOKIE_POLL_INTERVAL) => {
                    let current = snapshot_cookies_async(window.clone(), entry_url.clone()).await;
                    if !baseline_settled && initial_load_done.load(Ordering::SeqCst) {
                        let already_expected = !expected_cookies.is_empty()
                            && classify_session_outcome(&before_cookies, &current, &expected_cookies)
                                == SessionStatus::Authenticated;
                        if !already_expected {
                            before_cookies = current.clone();
                        }
                        baseline_settled = true;
                    }
                    if !current.is_empty() {
                        *latest_cookies
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner()) = current.clone();
                    }
                    if !expected_cookies.is_empty()
                        && classify_session_outcome(&before_cookies, &current, &expected_cookies)
                            == SessionStatus::Authenticated
                    {
                        auto_authenticated = true;
                        let _ = window.destroy();
                        break;
                    }
                }
            }
        }

        let after_cookies = latest_cookies
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let status = if auto_authenticated {
            SessionStatus::Authenticated
        } else {
            classify_session_outcome(&before_cookies, &after_cookies, &expected_cookies)
        };

        Ok(WebviewSessionOpenResult { status })
    }

    pub async fn extract_media(
        &self,
        app: &AppHandle,
        request: WebviewExtractRequest,
    ) -> Result<WebviewExtractResult, WebviewError> {
        let partition = validate_partition(&request.partition)?;
        validate_profile_partition(partition, request.profile)?;
        let entry_url = validate_entry_url(partition, &request.url)?;
        let timeout = clamp_timeout_ms(request.timeout_ms);

        let coordinator = self.coordinator(partition);
        let _guard = coordinator.op_lock.lock().await;

        let session_dir = self.session_directory(partition);
        ensure_directory(&session_dir)?;

        let nonce = Uuid::new_v4().simple().to_string();
        let script = request.profile.build_extraction_script(&nonce);
        let label = format!(
            "wv-extract-{}-{}",
            partition.as_str(),
            Uuid::new_v4().simple()
        );

        let (result_tx, result_rx) = oneshot::channel::<WebviewExtractResult>();
        let result_tx = Arc::new(StdMutex::new(Some(result_tx)));
        let title_tx = result_tx.clone();
        let title_nonce = nonce.clone();

        let window = WebviewWindowBuilder::new(app, &label, WebviewUrl::External(entry_url))
            .title("AT Video Background Extractor")
            .inner_size(1280.0, 800.0)
            .visible(false)
            .data_directory(session_dir)
            .initialization_script(&script)
            .on_navigation(move |url| validate_navigation_url(partition, url))
            .on_new_window(|_, _| NewWindowResponse::Deny)
            .on_document_title_changed(move |_window, title| {
                if let Some(parsed) = parse_bridge_title(&title_nonce, &title) {
                    if let Some(tx) = title_tx
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .take()
                    {
                        let _ = tx.send(parsed);
                    }
                }
            })
            .build()
            .map_err(|error| {
                WebviewError::new(
                    "WEBVIEW_EXTRACT_INIT_FAILED",
                    format!("无法启动后台提取窗口：{error}"),
                )
            })?;

        *coordinator
            .active_extract_label
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(label.clone());

        let destroy_tx = result_tx.clone();
        window.on_window_event(move |event| {
            if matches!(event, WindowEvent::Destroyed) {
                if let Some(tx) = destroy_tx
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .take()
                {
                    let _ = tx.send(WebviewExtractResult::AuthRequired {
                        message: "后台提取已中止，请登录或重试".to_string(),
                    });
                }
            }
        });

        let outcome = match tokio::time::timeout(timeout, result_rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => WebviewExtractResult::AuthRequired {
                message: "页面未返回视频地址，请先登录或完成验证".to_string(),
            },
            Err(_) => WebviewExtractResult::AuthRequired {
                message: "页面加载超时且未获取到视频地址，可能需要先登录或完成验证".to_string(),
            },
        };

        {
            let mut active = coordinator
                .active_extract_label
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if active.as_deref() == Some(label.as_str()) {
                *active = None;
            }
        }
        let _ = window.destroy();

        Ok(outcome)
    }

    pub async fn clear_session(
        &self,
        app: &AppHandle,
        partition_raw: &str,
    ) -> Result<(), WebviewError> {
        let partition = validate_partition(partition_raw)?;
        let coordinator = self.coordinator(partition);
        self.cancel_active_extract(app, &coordinator);
        let _guard = coordinator.op_lock.lock().await;

        let session_dir = self.session_directory(partition);
        remove_session_directory(&session_dir)
    }
}

async fn snapshot_cookies_async(window: WebviewWindow, url: Url) -> BTreeMap<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let mut snapshot = BTreeMap::new();
        if let Ok(cookies) = window.cookies_for_url(url) {
            for cookie in cookies {
                snapshot.insert(cookie.name().to_string(), cookie.value().to_string());
            }
        }
        snapshot
    })
    .await
    .unwrap_or_default()
}

fn ensure_directory(path: &PathBuf) -> Result<(), WebviewError> {
    fs::create_dir_all(path).map_err(|error| {
        WebviewError::new(
            "WEBVIEW_SESSION_IO_FAILED",
            format!("无法准备会话目录：{error}"),
        )
    })
}

fn remove_session_directory(path: &PathBuf) -> Result<(), WebviewError> {
    if !path.exists() {
        return Ok(());
    }
    fs::remove_dir_all(path).map_err(|error| {
        WebviewError::new(
            "WEBVIEW_SESSION_CLEAR_FAILED",
            format!("清除会话目录失败：{error}"),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_directory_is_isolated_and_cleared_cleanly() {
        let root = std::env::temp_dir().join(format!("atvideo-wv-test-{}", Uuid::new_v4()));
        let runtime = ExternalWebviewRuntime::new(root.clone());
        let douyin_dir = runtime.session_directory(WebviewPartition::Douyin);
        assert_eq!(douyin_dir, root.join("douyin"));

        ensure_directory(&douyin_dir).unwrap();
        let marker = douyin_dir.join("cookies.sqlite");
        fs::write(&marker, b"test").unwrap();
        assert!(marker.exists());

        remove_session_directory(&douyin_dir).unwrap();
        assert!(!douyin_dir.exists());
        // Idempotent when already missing.
        remove_session_directory(&douyin_dir).unwrap();

        let _ = fs::remove_dir_all(&root);
    }
}
