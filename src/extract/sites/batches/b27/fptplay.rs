//! FPT Play (`fptplay.vn/xem-video/<slug>-<id>[/tap-<n>]`): the stream API, signed the way the web player signs it
//! (an `st` token: MD5 of a fixed prefix, the expiry and the path, base64url), gives the HLS link. Vietnam only.

use super::common::{md5_hex, now_secs};
use crate::extract::util::{html_unescape, jstr, meta};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

/// (id, episode number from the URL).
fn parse(url: &str) -> Option<(String, Option<u32>)> {
    let re = crate::extract::util::regex_cached(r"^https?://fptplay\.vn/xem-video/[^/]+-(\w+)(?:/tap-(\d+)?/?(?:[?#]|$)|)").ok()?;
    let c = re.captures(url)?;
    Some((c[1].to_string(), c.get(2).and_then(|e| e.as_str().parse().ok())))
}

pub fn matches(url: &str) -> bool {
    parse(url).is_some()
}

/// The signed stream API link for episode index `ep` (0-based), expiring at `expiry`.
fn api_url(id: &str, ep: u32, expiry: i64) -> String {
    let path = format!("/api/v6.2_w/stream/vod/{id}/{ep}/auto_vip");
    let hex = md5_hex(format!("WEBv6Dkdsad90dasdjlALDDDS{expiry}{path}").as_bytes()).to_uppercase();
    let bytes: Vec<u8> = (0..hex.len() / 2).filter_map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).ok()).collect();
    let st = crate::extract::ws::b64(&bytes).replace('+', "-").replace('/', "_").replace('=', "");
    format!("https://api.fptplay.net{path}?st={st}&e={expiry}")
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (id, ep) = parse(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let html = http.get_text(url, &[]).await.map(|(_, h)| h).unwrap_or_default();
    let page_title = super::common::cap(r#"(?s)<h4\s+class="mb-1 text-2xl text-white"[^>]*>(.+)</h4>"#, &html, "").map(|t| html_unescape(t.trim()));
    let episode = match &page_title {
        Some(_) => super::common::cap(r#"<p.+title="([^">]+)"\s+class="epi-title active""#, &html, ""),
        None => ep.map(|e| e.to_string()),
    };
    let title = page_title.or_else(|| meta(&html, &["og:title", "twitter:title"]));
    let api = api_url(&id, ep.map(|e| e.saturating_sub(1)).unwrap_or(0), now_secs() + 10800);
    let (status, v) = http.get_json_status(&api, &[("Referer", "https://fptplay.vn/"), ("Origin", "https://fptplay.vn")]).await.map_err(|e| {
        if e.code == "HTTP_STATUS" && e.message.contains("403") {
            ExtractError::new("GEO_BLOCKED", "FPT Play: this video is only available in Vietnam")
        } else {
            e
        }
    })?;
    let Some(link) = jstr(&v, &["data", "url"]).filter(|u| u.starts_with("http")) else {
        let msg = jstr(&v, &["msg"]).or_else(|| jstr(&v, &["message"])).unwrap_or_default();
        if status == 403 || msg.to_lowercase().contains("quốc gia") || msg.to_lowercase().contains("region") {
            return Err(ExtractError::new("GEO_BLOCKED", "FPT Play: this video is only available in Vietnam"));
        }
        if status == 401 || msg.to_lowercase().contains("đăng nhập") || msg.to_lowercase().contains("login") {
            return Err(ExtractError::login("FPT Play: this video needs an FPT Play account"));
        }
        return Err(ExtractError::unavailable(format!("FPT Play: no stream ({})", if msg.is_empty() { format!("HTTP {status}") } else { msg })));
    };
    let title = [title, episode].into_iter().flatten().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" - ");
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: if title.is_empty() { id.clone() } else { title },
        extractor: "fptplay".into(),
        webpage_url: url.to_string(),
        description: meta(&html, &["og:description", "twitter:description"]),
        thumbnail: meta(&html, &["og:image"]),
        formats: vec![Format::hls("hls", &link)],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_token() {
        assert_eq!(parse("https://fptplay.vn/xem-video/nhan-duyen-dai-nhan-xin-dung-buoc-621a123016f369ebbde55945"), Some(("621a123016f369ebbde55945".into(), None)));
        assert_eq!(parse("https://fptplay.vn/xem-video/ma-toi-la-dai-gia-61f3aa8a6b3b1d2e73c60eb5/tap-3"), Some(("61f3aa8a6b3b1d2e73c60eb5".into(), Some(3))));
        assert!(!matches("https://fptplay.vn/"));
        // Checked against yt-dlp's convert() for the same inputs.
        assert_eq!(
            api_url("621a123016f369ebbde55945", 0, 1798024000),
            "https://api.fptplay.net/api/v6.2_w/stream/vod/621a123016f369ebbde55945/0/auto_vip?st=LaSIAUFUMQGm1O8T64mfow&e=1798024000"
        );
    }
}
