use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WebviewPartition {
    Douyin,
}

impl WebviewPartition {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Douyin => "douyin",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "douyin" => Some(Self::Douyin),
            _ => None,
        }
    }

    pub fn entry_hosts(self) -> &'static [&'static str] {
        match self {
            Self::Douyin => &[
                "www.douyin.com",
                "douyin.com",
                "www.iesdouyin.com",
                "m.douyin.com",
            ],
        }
    }

    pub fn navigation_host_suffixes(self) -> &'static [&'static str] {
        match self {
            Self::Douyin => &[
                "douyin.com",
                "iesdouyin.com",
                "snssdk.com",
                "bytedance.com",
                "zijieapi.com",
            ],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WebviewExtractProfile {
    DouyinVideo,
}

impl WebviewExtractProfile {
    pub fn allowed_partition(self) -> WebviewPartition {
        match self {
            Self::DouyinVideo => WebviewPartition::Douyin,
        }
    }

    pub fn build_extraction_script(self, nonce: &str) -> String {
        match self {
            Self::DouyinVideo => build_douyin_video_script(nonce),
        }
    }
}

fn build_douyin_video_script(nonce: &str) -> String {
    let escaped_nonce = serde_json::to_string(nonce).expect("nonce serializes to JSON string");
    format!(
        r##"(function() {{
  const NONCE = {escaped_nonce};
  const PREFIX = "__ATVIDEO_BRIDGE__:" + NONCE + ":";
  let reported = false;
  let lastAuthHint = "";
  const startedAt = Date.now();

  function report(payload) {{
    if (reported) return;
    reported = true;
    try {{
      document.title = PREFIX + JSON.stringify(payload);
    }} catch (_) {{}}
  }}

  function isProbeMediaUrl(url) {{
    const lower = url.toLowerCase();
    return (
      lower.includes("douyinstatic.com")
      || lower.includes("/obj/douyin-pc-web/")
      || lower.includes("uuu_265")
      || lower.includes("uuu_264")
    );
  }}

  function validHttpUrl(value) {{
    if (typeof value !== "string") return null;
    const trimmed = value.trim();
    if (!/^https?:\/\//i.test(trimmed)) return null;
    if (isProbeMediaUrl(trimmed)) return null;
    return trimmed;
  }}

  function pickUrlFromPlayAddr(playAddr) {{
    if (!playAddr || typeof playAddr !== "object") return null;
    const list = playAddr.url_list || playAddr.urlList;
    if (Array.isArray(list)) {{
      for (const candidate of list) {{
        const url = validHttpUrl(candidate);
        if (url) return url;
      }}
    }}
    return null;
  }}

  function extractFromAweme(item) {{
    if (!item || typeof item !== "object") return null;
    const video = item.video;
    if (!video || typeof video !== "object") return null;
    let mediaUrl = pickUrlFromPlayAddr(video.play_addr || video.playAddr);
    if (!mediaUrl && Array.isArray(video.bit_rate)) {{
      for (const entry of video.bit_rate) {{
        mediaUrl = pickUrlFromPlayAddr(entry && entry.play_addr);
        if (mediaUrl) break;
      }}
    }}
    if (!mediaUrl) return null;
    const desc = typeof item.desc === "string" && item.desc.trim() ? item.desc.trim() : "";
    return {{ mediaUrl, title: desc }};
  }}

  function scanJsonObject(root, depth) {{
    if (!root || typeof root !== "object" || depth > 6) return null;
    if (root.aweme_detail) {{
      const found = extractFromAweme(root.aweme_detail);
      if (found) return found;
    }}
    if (Array.isArray(root.item_list)) {{
      for (const item of root.item_list) {{
        const found = extractFromAweme(item);
        if (found) return found;
      }}
    }}
    if (Array.isArray(root.aweme_list)) {{
      for (const item of root.aweme_list) {{
        const found = extractFromAweme(item);
        if (found) return found;
      }}
    }}
    const keys = Object.keys(root);
    for (const key of keys) {{
      if (key === "videoInfoRes" || key === "loaderData" || key === "data") {{
        const found = scanJsonObject(root[key], depth + 1);
        if (found) return found;
      }}
    }}
    return null;
  }}

  function inspectTextPayload(text) {{
    if (reported || typeof text !== "string" || text.length < 40) return;
    if (!text.includes("play_addr") && !text.includes("aweme_detail") && !text.includes("item_list")) return;
    try {{
      const parsed = JSON.parse(text);
      const found = scanJsonObject(parsed, 0);
      if (found) {{
        report({{
          status: "ok",
          title: (found.title || pageTitle()).slice(0, 200),
          mediaUrl: found.mediaUrl
        }});
      }}
    }} catch (_) {{}}
  }}

  function pageTitle() {{
    const raw = (document.title || "").trim();
    if (!raw || raw.startsWith("__ATVIDEO_BRIDGE__:")) return "";
    return raw.replace(/\s*-\s*抖音\s*$/, "").trim();
  }}

  const origFetch = window.fetch;
  if (typeof origFetch === "function") {{
    window.fetch = function(...args) {{
      return origFetch.apply(this, args).then((response) => {{
        try {{
          response.clone().text().then(inspectTextPayload).catch(() => {{}});
        }} catch (_) {{}}
        return response;
      }});
    }};
  }}

  const origSend = XMLHttpRequest.prototype.send;
  XMLHttpRequest.prototype.send = function(...args) {{
    this.addEventListener("load", () => {{
      try {{
        if (!this.responseType || this.responseType === "text") {{
          inspectTextPayload(this.responseText);
        }}
      }} catch (_) {{}}
    }});
    return origSend.apply(this, args);
  }};

  function detectAuthOrCaptcha() {{
    const href = String(location.href || "");
    if (/captcha|verify|login|passport/i.test(href)) {{
      return "抖音页面需要登录或完成验证，请点击「登录抖音」";
    }}
    if (
      document.querySelector("#captcha_container, .captcha_verify_container, [class*='secsdk-captcha']")
    ) {{
      return "抖音触发验证，请点击「登录抖音」在窗口中完成验证";
    }}
    const bodyText = (document.body && document.body.innerText) || "";
    if (/验证码|滑动拼图|请先登录|登录后查看更多/.test(bodyText) && !document.querySelector("video")) {{
      return "抖音页面需要登录或验证，请点击「登录抖音」";
    }}
    return "";
  }}

  function pollDom() {{
    if (reported) return;
    try {{
      if (window._ROUTER_DATA) {{
        const found = scanJsonObject(window._ROUTER_DATA, 0);
        if (found) {{
          report({{
            status: "ok",
            title: (found.title || pageTitle()).slice(0, 200),
            mediaUrl: found.mediaUrl
          }});
          return;
        }}
      }}
      const renderEl = document.getElementById("RENDER_DATA");
      if (renderEl && renderEl.textContent) {{
        try {{
          inspectTextPayload(decodeURIComponent(renderEl.textContent));
          if (reported) return;
        }} catch (_) {{}}
      }}
      const videos = document.querySelectorAll("video");
      for (const video of videos) {{
        const direct = validHttpUrl(video.currentSrc) || validHttpUrl(video.src);
        if (direct) {{
          report({{ status: "ok", title: pageTitle().slice(0, 200), mediaUrl: direct }});
          return;
        }}
        const sources = video.querySelectorAll("source");
        for (const source of sources) {{
          const srcUrl = validHttpUrl(source.src);
          if (srcUrl) {{
            report({{ status: "ok", title: pageTitle().slice(0, 200), mediaUrl: srcUrl }});
            return;
          }}
        }}
      }}
      const authHint = detectAuthOrCaptcha();
      if (authHint) {{
        lastAuthHint = authHint;
        if (Date.now() - startedAt >= 3500) {{
          report({{ status: "auth_required", message: lastAuthHint }});
          return;
        }}
      }}
    }} catch (_) {{}}
  }}

  setInterval(pollDom, 350);
}})();"##
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn douyin_script_filters_hevc_probe_placeholder_videos() {
        let script = WebviewExtractProfile::DouyinVideo.build_extraction_script("nonce-test");
        assert!(script.contains("douyinstatic.com"));
        assert!(script.contains("uuu_265"));
    }
}
