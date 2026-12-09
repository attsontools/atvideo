use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    time::Duration,
};

use reqwest::{header::LOCATION, Method};
use url::Url;

pub(crate) const MAX_URL_LENGTH: usize = 8192;
pub(crate) const MAX_REDIRECTS: usize = 5;

pub(crate) const DEFAULT_USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 \
    (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SchemePolicy {
    HttpAndHttps,
    HttpsOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TargetPolicy {
    PublicOnly,
    #[cfg(test)]
    AllowLoopbackForTests,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OutboundPolicy {
    pub schemes: SchemePolicy,
    pub target: TargetPolicy,
}

impl OutboundPolicy {
    pub(crate) const fn public_http_and_https() -> Self {
        Self {
            schemes: SchemePolicy::HttpAndHttps,
            target: TargetPolicy::PublicOnly,
        }
    }

    pub(crate) const fn public_https_only() -> Self {
        Self {
            schemes: SchemePolicy::HttpsOnly,
            target: TargetPolicy::PublicOnly,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct OutboundRequest {
    pub url: String,
    pub method: Method,
    pub platform: Option<String>,
    pub range: Option<String>,
    pub disable_gzip: bool,
    pub connect_timeout: Duration,
    pub read_timeout: Duration,
}

pub(crate) struct OutboundResponse {
    pub response: reqwest::Response,
    pub final_url: Url,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum OutboundError {
    InvalidUrl(String),
    TargetDenied(String),
    DnsFailed(String),
    ClientError(String),
    NetworkFailed(String),
    TooManyRedirects(String),
    InvalidRedirect(String),
}

pub(crate) fn platform_referer(platform: Option<&str>) -> Option<&'static str> {
    match platform {
        Some("douyin") => Some("https://www.douyin.com/"),
        Some("bilibili") => Some("https://www.bilibili.com/"),
        Some("xhs") => Some("https://www.xiaohongshu.com/"),
        _ => None,
    }
}

pub(crate) fn validate_outbound_url(
    raw: &str,
    policy: OutboundPolicy,
) -> Result<Url, OutboundError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_URL_LENGTH {
        return Err(OutboundError::InvalidUrl("地址为空或长度超限".into()));
    }
    let url = Url::parse(trimmed).map_err(|_| OutboundError::InvalidUrl("地址格式无效".into()))?;
    let scheme_ok = match policy.schemes {
        SchemePolicy::HttpAndHttps => matches!(url.scheme(), "http" | "https"),
        SchemePolicy::HttpsOnly => url.scheme() == "https",
    };
    if !scheme_ok || !url.username().is_empty() || url.password().is_some() {
        let message = match policy.schemes {
            SchemePolicy::HttpAndHttps => "仅支持不含凭据的 http/https 地址",
            SchemePolicy::HttpsOnly => "仅支持不含凭据的 https 地址",
        };
        return Err(OutboundError::InvalidUrl(message.into()));
    }
    let host = url
        .host_str()
        .ok_or_else(|| OutboundError::InvalidUrl("地址缺少主机名".into()))?;

    if policy.target == TargetPolicy::PublicOnly {
        let lower = host.to_ascii_lowercase();
        let trimmed_dot = lower.trim_end_matches('.');
        if trimmed_dot == "localhost"
            || trimmed_dot.ends_with(".localhost")
            || trimmed_dot.ends_with(".local")
        {
            return Err(OutboundError::TargetDenied("不允许访问本地主机地址".into()));
        }
        let unbracketed = lower.trim_start_matches('[').trim_end_matches(']');
        if let Ok(ip) = unbracketed.parse::<IpAddr>() {
            if is_disallowed_ip(ip) {
                return Err(OutboundError::TargetDenied(
                    "不允许访问私有、环回或元数据 IP 地址".into(),
                ));
            }
        }
    }

    Ok(url)
}

pub(crate) async fn resolve_and_validate_addrs(
    host: &str,
    port: u16,
    target: TargetPolicy,
) -> Result<Vec<SocketAddr>, OutboundError> {
    let resolved: Vec<SocketAddr> = tokio::net::lookup_host((host, port))
        .await
        .map_err(|error| OutboundError::DnsFailed(format!("域名解析失败：{error}")))?
        .collect();
    if resolved.is_empty() {
        return Err(OutboundError::DnsFailed("域名解析未返回可用地址".into()));
    }
    if target == TargetPolicy::PublicOnly {
        for addr in &resolved {
            if is_disallowed_ip(addr.ip()) {
                return Err(OutboundError::TargetDenied(
                    "目标地址解析到受限的本地或私有网络地址".into(),
                ));
            }
        }
    }
    Ok(resolved)
}

pub(crate) async fn fetch_with_validated_redirects(
    request: &OutboundRequest,
    policy: OutboundPolicy,
) -> Result<OutboundResponse, OutboundError> {
    let mut current_url = validate_outbound_url(&request.url, policy)?;
    let referer = platform_referer(request.platform.as_deref());

    for hop in 0..=MAX_REDIRECTS {
        let port = current_url
            .port_or_known_default()
            .ok_or_else(|| OutboundError::InvalidUrl("地址缺少端口".into()))?;

        let mut builder = reqwest::Client::builder()
            .user_agent(DEFAULT_USER_AGENT)
            .connect_timeout(request.connect_timeout)
            .read_timeout(request.read_timeout)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy();
        if request.disable_gzip {
            builder = builder.no_gzip();
        }

        match current_url.host() {
            Some(url::Host::Domain(domain)) => {
                let addrs = resolve_and_validate_addrs(domain, port, policy.target).await?;
                builder = builder.resolve_to_addrs(domain, &addrs);
            }
            Some(url::Host::Ipv4(ip)) => {
                if policy.target == TargetPolicy::PublicOnly && is_disallowed_ip(IpAddr::V4(ip)) {
                    return Err(OutboundError::TargetDenied(
                        "目标地址解析到受限的本地或私有网络地址".into(),
                    ));
                }
            }
            Some(url::Host::Ipv6(ip)) => {
                if policy.target == TargetPolicy::PublicOnly && is_disallowed_ip(IpAddr::V6(ip)) {
                    return Err(OutboundError::TargetDenied(
                        "目标地址解析到受限的本地或私有网络地址".into(),
                    ));
                }
            }
            None => return Err(OutboundError::InvalidUrl("地址缺少主机名".into())),
        }

        let client = builder
            .build()
            .map_err(|error| OutboundError::ClientError(format!("构造请求客户端失败：{error}")))?;

        let mut req = client
            .request(request.method.clone(), current_url.clone())
            .header("Accept", "*/*")
            .header("Accept-Language", "zh-CN,zh;q=0.9");
        if request.disable_gzip {
            req = req.header("Accept-Encoding", "identity");
        }
        if let Some(ref_url) = referer {
            req = req.header("Referer", ref_url);
        }
        if let Some(range) = request.range.as_deref() {
            req = req.header("Range", range);
        }

        let resp = req
            .send()
            .await
            .map_err(|error| OutboundError::NetworkFailed(format!("网络请求失败：{error}")))?;

        if resp.status().is_redirection() {
            if hop == MAX_REDIRECTS {
                return Err(OutboundError::TooManyRedirects("跳转次数过多".into()));
            }
            let location = resp
                .headers()
                .get(LOCATION)
                .and_then(|value| value.to_str().ok())
                .ok_or_else(|| OutboundError::InvalidRedirect("跳转响应缺少目标地址".into()))?;
            let next_url = current_url
                .join(location)
                .map_err(|_| OutboundError::InvalidRedirect("跳转目标地址无效".into()))?;
            current_url = validate_outbound_url(next_url.as_str(), policy)?;
            continue;
        }

        return Ok(OutboundResponse {
            response: resp,
            final_url: current_url,
        });
    }

    Err(OutboundError::NetworkFailed("未收到有效响应".into()))
}

pub(crate) fn is_disallowed_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_disallowed_ipv4(v4),
        IpAddr::V6(v6) => is_disallowed_ipv6(v6),
    }
}

fn is_disallowed_ipv4(v4: Ipv4Addr) -> bool {
    let [a, b, _, _] = v4.octets();
    v4.is_private()
        || v4.is_loopback()
        || v4.is_link_local()
        || v4.is_broadcast()
        || v4.is_documentation()
        || v4.is_unspecified()
        || v4.is_multicast()
        || a == 0
        || (a == 100 && (64..=127).contains(&b))
        || (a == 198 && (b == 18 || b == 19))
        || a >= 240
}

fn is_disallowed_ipv6(v6: Ipv6Addr) -> bool {
    if let Some(mapped) = v6.to_ipv4_mapped() {
        return is_disallowed_ipv4(mapped);
    }
    let seg0 = v6.segments()[0];
    v6.is_loopback()
        || v6.is_unspecified()
        || v6.is_multicast()
        || (seg0 & 0xfe00) == 0xfc00
        || (seg0 & 0xffc0) == 0xfe80
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforces_https_only_policy_and_rejects_private_targets() {
        let https_policy = OutboundPolicy::public_https_only();
        assert!(
            validate_outbound_url("https://v95-aw-web.douyinvod.com/a.mp4", https_policy).is_ok()
        );
        assert!(
            validate_outbound_url("http://v95-aw-web.douyinvod.com/a.mp4", https_policy).is_err()
        );
        assert!(
            validate_outbound_url("https://user:pass@cdn.example.com/a.mp4", https_policy).is_err()
        );
        assert!(validate_outbound_url("https://127.0.0.1/a.mp4", https_policy).is_err());
        assert!(
            validate_outbound_url("https://169.254.169.254/latest/meta-data/", https_policy)
                .is_err()
        );
        assert!(validate_outbound_url("https://10.0.0.1/internal.mp4", https_policy).is_err());
        assert!(validate_outbound_url("https://localhost./a.mp4", https_policy).is_err());
        assert!(validate_outbound_url("https://[::1]/loopback.mp4", https_policy).is_err());
    }

    #[tokio::test]
    async fn enforces_redirect_hop_limit_missing_location_and_ipv6_literal_requests() {
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::TcpListener,
        };

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            for _ in 0..7 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 1024];
                let n = stream.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                if req.starts_with("GET /loop ") {
                    let resp = format!(
                        "HTTP/1.1 302 Found\r\nLocation: http://{addr}/loop\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                    stream.write_all(resp.as_bytes()).await.unwrap();
                } else if req.starts_with("GET /noloc ") {
                    let resp =
                        "HTTP/1.1 302 Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    stream.write_all(resp.as_bytes()).await.unwrap();
                }
            }
        });

        let test_policy = OutboundPolicy {
            schemes: SchemePolicy::HttpAndHttps,
            target: TargetPolicy::AllowLoopbackForTests,
        };

        let too_many = fetch_with_validated_redirects(
            &OutboundRequest {
                url: format!("http://{addr}/loop"),
                method: Method::GET,
                platform: None,
                range: None,
                disable_gzip: false,
                connect_timeout: Duration::from_secs(5),
                read_timeout: Duration::from_secs(5),
            },
            test_policy,
        )
        .await;
        assert!(matches!(too_many, Err(OutboundError::TooManyRedirects(_))));

        let missing_loc = fetch_with_validated_redirects(
            &OutboundRequest {
                url: format!("http://{addr}/noloc"),
                method: Method::GET,
                platform: None,
                range: None,
                disable_gzip: false,
                connect_timeout: Duration::from_secs(5),
                read_timeout: Duration::from_secs(5),
            },
            test_policy,
        )
        .await;
        assert!(matches!(
            missing_loc,
            Err(OutboundError::InvalidRedirect(_))
        ));

        server.await.unwrap();

        if let Ok(v6_listener) = TcpListener::bind("[::1]:0").await {
            let v6_addr = v6_listener.local_addr().unwrap();
            let v6_server = tokio::spawn(async move {
                let (mut stream, _) = v6_listener.accept().await.unwrap();
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf).await.unwrap();
                let resp = "HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK";
                stream.write_all(resp.as_bytes()).await.unwrap();
            });
            let v6_resp = fetch_with_validated_redirects(
                &OutboundRequest {
                    url: format!("http://{v6_addr}/v6"),
                    method: Method::GET,
                    platform: None,
                    range: None,
                    disable_gzip: true,
                    connect_timeout: Duration::from_secs(5),
                    read_timeout: Duration::from_secs(5),
                },
                test_policy,
            )
            .await
            .unwrap();
            assert_eq!(v6_resp.response.status(), reqwest::StatusCode::OK);
            v6_server.await.unwrap();
        }
    }

    #[test]
    fn maps_only_known_platforms_to_static_referers() {
        assert_eq!(
            platform_referer(Some("douyin")),
            Some("https://www.douyin.com/")
        );
        assert_eq!(
            platform_referer(Some("bilibili")),
            Some("https://www.bilibili.com/")
        );
        assert_eq!(
            platform_referer(Some("xhs")),
            Some("https://www.xiaohongshu.com/")
        );
        assert_eq!(platform_referer(Some("youtube")), None);
        assert_eq!(platform_referer(Some("evil\r\nX-Test: 1")), None);
        assert_eq!(platform_referer(None), None);
    }
}
