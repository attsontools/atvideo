use std::{collections::BTreeMap, net::IpAddr, time::Duration};

use serde::{Deserialize, Serialize};
use url::Url;

use super::profiles::{WebviewExtractProfile, WebviewPartition};

pub const DEFAULT_EXTRACT_TIMEOUT_MS: u64 = 20_000;
pub const MIN_EXTRACT_TIMEOUT_MS: u64 = 5_000;
pub const MAX_EXTRACT_TIMEOUT_MS: u64 = 30_000;
const MAX_EXPECTED_COOKIES: usize = 16;
const MAX_COOKIE_NAME_LEN: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WebviewError {
    pub code: String,
    pub message: String,
    pub retryable: bool,
}

impl WebviewError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            retryable: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum WebviewExtractResult {
    Ok {
        title: String,
        #[serde(rename = "mediaUrl")]
        media_url: String,
    },
    AuthRequired {
        message: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    Authenticated,
    Updated,
    Cancelled,
}

pub fn validate_partition(raw: &str) -> Result<WebviewPartition, WebviewError> {
    WebviewPartition::parse(raw)
        .ok_or_else(|| WebviewError::new("WEBVIEW_INVALID_PARTITION", "不支持的 WebView 会话分区"))
}

pub fn validate_entry_url(partition: WebviewPartition, raw_url: &str) -> Result<Url, WebviewError> {
    if raw_url.len() > 8192 {
        return Err(WebviewError::new(
            "WEBVIEW_INVALID_URL",
            "目标链接长度超出限制",
        ));
    }
    let url = Url::parse(raw_url)
        .map_err(|_| WebviewError::new("WEBVIEW_INVALID_URL", "目标链接格式无效"))?;
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
        return Err(WebviewError::new(
            "WEBVIEW_INVALID_URL",
            "仅支持不含凭据的 HTTPS 目标链接",
        ));
    }
    let host = url
        .host_str()
        .ok_or_else(|| WebviewError::new("WEBVIEW_INVALID_URL", "目标链接缺少主机名"))?;
    if is_disallowed_host(host)
        || !partition
            .entry_hosts()
            .iter()
            .any(|allowed| host.eq_ignore_ascii_case(allowed))
    {
        return Err(WebviewError::new(
            "WEBVIEW_HOST_NOT_ALLOWED",
            "目标主机不在允许的白名单范围内",
        ));
    }
    Ok(url)
}

pub fn validate_navigation_url(partition: WebviewPartition, url: &Url) -> bool {
    if url.as_str() == "about:blank" {
        return true;
    }
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    if is_disallowed_host(host) {
        return false;
    }
    let lower = host.to_ascii_lowercase();
    partition
        .navigation_host_suffixes()
        .iter()
        .any(|suffix| lower == *suffix || lower.ends_with(&format!(".{suffix}")))
}

pub fn validate_profile_partition(
    partition: WebviewPartition,
    profile: WebviewExtractProfile,
) -> Result<(), WebviewError> {
    if profile.allowed_partition() != partition {
        return Err(WebviewError::new(
            "WEBVIEW_PROFILE_MISMATCH",
            "提取配置与会话分区不匹配",
        ));
    }
    Ok(())
}

pub fn validate_expected_cookies(names: &[String]) -> Result<Vec<String>, WebviewError> {
    if names.len() > MAX_EXPECTED_COOKIES {
        return Err(WebviewError::new(
            "WEBVIEW_INVALID_PARAMS",
            "预期 Cookie 数量超出限制",
        ));
    }
    let mut validated = Vec::with_capacity(names.len());
    for name in names {
        if name.is_empty()
            || name.len() > MAX_COOKIE_NAME_LEN
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        {
            return Err(WebviewError::new(
                "WEBVIEW_INVALID_PARAMS",
                "预期 Cookie 名称格式无效",
            ));
        }
        validated.push(name.clone());
    }
    Ok(validated)
}

pub fn validate_media_url(raw_url: &str) -> Result<String, WebviewError> {
    if raw_url.len() > 8192 {
        return Err(WebviewError::new(
            "WEBVIEW_INVALID_MEDIA_URL",
            "视频地址超出长度限制",
        ));
    }
    let url = Url::parse(raw_url)
        .map_err(|_| WebviewError::new("WEBVIEW_INVALID_MEDIA_URL", "视频地址格式无效"))?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(WebviewError::new(
            "WEBVIEW_INVALID_MEDIA_URL",
            "仅允许不含凭据的 http/https 视频地址",
        ));
    }
    let host = url
        .host_str()
        .ok_or_else(|| WebviewError::new("WEBVIEW_INVALID_MEDIA_URL", "视频地址缺少主机名"))?;
    if is_disallowed_host(host) {
        return Err(WebviewError::new(
            "WEBVIEW_INVALID_MEDIA_URL",
            "视频地址指向不允许的本地或 IP 主机",
        ));
    }
    Ok(url.to_string())
}

pub fn clamp_timeout_ms(timeout_ms: Option<u64>) -> Duration {
    let clamped = timeout_ms
        .unwrap_or(DEFAULT_EXTRACT_TIMEOUT_MS)
        .clamp(MIN_EXTRACT_TIMEOUT_MS, MAX_EXTRACT_TIMEOUT_MS);
    Duration::from_millis(clamped)
}

pub fn parse_bridge_title(nonce: &str, title: &str) -> Option<WebviewExtractResult> {
    let prefix = format!("__ATVIDEO_BRIDGE__:{nonce}:");
    let json_text = title.strip_prefix(&prefix)?;
    let parsed: WebviewExtractResult = serde_json::from_str(json_text).ok()?;
    match parsed {
        WebviewExtractResult::Ok { title, media_url } => {
            let safe_url = validate_media_url(&media_url).ok()?;
            Some(WebviewExtractResult::Ok {
                title: title.trim().to_string(),
                media_url: safe_url,
            })
        }
        WebviewExtractResult::AuthRequired { message } => {
            let trimmed = message.trim();
            Some(WebviewExtractResult::AuthRequired {
                message: if trimmed.is_empty() {
                    "页面需要登录或验证后才能提取".to_string()
                } else {
                    trimmed.to_string()
                },
            })
        }
    }
}

pub fn classify_session_outcome(
    before: &BTreeMap<String, String>,
    after: &BTreeMap<String, String>,
    expected_cookies: &[String],
) -> SessionStatus {
    let expected_changed = expected_cookies.iter().any(|name| {
        after
            .get(name)
            .is_some_and(|val| !val.is_empty() && before.get(name) != Some(val))
    });
    if expected_changed {
        return SessionStatus::Authenticated;
    }
    if after != before && !after.is_empty() {
        return SessionStatus::Updated;
    }
    SessionStatus::Cancelled
}

fn is_disallowed_host(host: &str) -> bool {
    if host.eq_ignore_ascii_case("localhost") || host.ends_with(".local") {
        return true;
    }
    host.parse::<IpAddr>().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_partition_whitelist_and_rejects_traversal() {
        assert_eq!(
            validate_partition("douyin").unwrap(),
            WebviewPartition::Douyin
        );
        assert!(validate_partition("../douyin").is_err());
        assert!(validate_partition("unknown").is_err());
        assert!(validate_partition("").is_err());
    }

    #[test]
    fn validates_entry_url_against_scheme_credentials_ip_and_host_whitelist() {
        assert!(
            validate_entry_url(WebviewPartition::Douyin, "https://www.douyin.com/video/123")
                .is_ok()
        );
        assert!(validate_entry_url(WebviewPartition::Douyin, "https://www.douyin.com/").is_ok());
        assert!(validate_entry_url(WebviewPartition::Douyin, "http://www.douyin.com/").is_err());
        assert!(validate_entry_url(WebviewPartition::Douyin, "file:///etc/passwd").is_err());
        assert!(validate_entry_url(
            WebviewPartition::Douyin,
            "https://user:pass@www.douyin.com/"
        )
        .is_err());
        assert!(validate_entry_url(WebviewPartition::Douyin, "https://127.0.0.1/").is_err());
        assert!(validate_entry_url(WebviewPartition::Douyin, "https://example.com/").is_err());
    }

    #[test]
    fn navigation_guard_allows_douyin_auth_domains_and_blocks_external_or_local() {
        let ok_urls = [
            "about:blank",
            "https://www.douyin.com/video/7710637619499093258",
            "https://sso.douyin.com/login",
            "https://verify.snssdk.com/captcha",
        ];
        for raw in ok_urls {
            let url = Url::parse(raw).unwrap();
            assert!(
                validate_navigation_url(WebviewPartition::Douyin, &url),
                "{raw}"
            );
        }
        let blocked_urls = [
            "file:///etc/passwd",
            "http://www.douyin.com/",
            "https://127.0.0.1:8080/",
            "https://evil.com/douyin.com",
            "https://douyin.com.evil.com/",
            "https://user:secret@www.douyin.com/",
        ];
        for raw in blocked_urls {
            let url = Url::parse(raw).unwrap();
            assert!(
                !validate_navigation_url(WebviewPartition::Douyin, &url),
                "{raw}"
            );
        }
    }

    #[test]
    fn media_url_validation_rejects_blob_javascript_file_and_local_hosts() {
        assert_eq!(
            validate_media_url("https://v26-web.douyinvod.com/video/test.mp4").unwrap(),
            "https://v26-web.douyinvod.com/video/test.mp4"
        );
        assert!(validate_media_url("blob:https://www.douyin.com/123").is_err());
        assert!(validate_media_url("javascript:alert(1)").is_err());
        assert!(validate_media_url("file:///tmp/a.mp4").is_err());
        assert!(validate_media_url("data:video/mp4;base64,AAAA").is_err());
        assert!(validate_media_url("https://127.0.0.1/video.mp4").is_err());
        assert!(validate_media_url("https://user:pass@v26-web.douyinvod.com/a.mp4").is_err());
    }

    #[test]
    fn clamps_timeout_within_safe_bounds() {
        assert_eq!(clamp_timeout_ms(None), Duration::from_millis(20_000));
        assert_eq!(clamp_timeout_ms(Some(100)), Duration::from_millis(5_000));
        assert_eq!(
            clamp_timeout_ms(Some(120_000)),
            Duration::from_millis(30_000)
        );
        assert_eq!(
            clamp_timeout_ms(Some(15_000)),
            Duration::from_millis(15_000)
        );
    }

    #[test]
    fn parses_bridge_title_only_for_matching_nonce_and_valid_media_url() {
        let valid = r#"__ATVIDEO_BRIDGE__:nonce-1:{"status":"ok","title":"测试视频","mediaUrl":"https://v26-web.douyinvod.com/a.mp4"}"#;
        assert_eq!(
            parse_bridge_title("nonce-1", valid),
            Some(WebviewExtractResult::Ok {
                title: "测试视频".into(),
                media_url: "https://v26-web.douyinvod.com/a.mp4".into(),
            })
        );
        assert_eq!(parse_bridge_title("wrong-nonce", valid), None);

        let blob = r#"__ATVIDEO_BRIDGE__:nonce-1:{"status":"ok","title":"x","mediaUrl":"blob:https://www.douyin.com/1"}"#;
        assert_eq!(parse_bridge_title("nonce-1", blob), None);

        let auth = r#"__ATVIDEO_BRIDGE__:nonce-1:{"status":"auth_required","message":"请登录"}"#;
        assert_eq!(
            parse_bridge_title("nonce-1", auth),
            Some(WebviewExtractResult::AuthRequired {
                message: "请登录".into(),
            })
        );
    }

    #[test]
    fn classifies_cookie_session_outcomes_without_hardcoding_site_names() {
        let before = BTreeMap::from([("ttwid".into(), "old".into())]);
        let same = before.clone();
        assert_eq!(
            classify_session_outcome(&before, &same, &["sessionid".into()]),
            SessionStatus::Cancelled
        );

        let updated = BTreeMap::from([("ttwid".into(), "new".into())]);
        assert_eq!(
            classify_session_outcome(&before, &updated, &["sessionid".into()]),
            SessionStatus::Updated
        );

        let authed = BTreeMap::from([
            ("ttwid".into(), "old".into()),
            ("sessionid".into(), "abc".into()),
        ]);
        assert_eq!(
            classify_session_outcome(&before, &authed, &["sessionid".into()]),
            SessionStatus::Authenticated
        );
    }

    #[test]
    fn validates_expected_cookie_names() {
        assert_eq!(
            validate_expected_cookies(&["sessionid".into(), "sessionid_ss".into()]).unwrap(),
            vec!["sessionid", "sessionid_ss"]
        );
        assert!(validate_expected_cookies(&["bad name".into()]).is_err());
        assert!(validate_expected_cookies(&["".into()]).is_err());
        assert!(validate_expected_cookies(&vec!["a".into(); 17]).is_err());
    }
}
