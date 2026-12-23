//! CamSoda live rooms (`camsoda.com/<room>`), as yt-dlp's Camsoda extractor: the `vtoken` API (asked as a guest)
//! gives a live room's edge servers, stream name and token, which make its HLS playlist. An offline room answers
//! `NOT_LIVE`; a private show is unavailable.

use super::common::{media, rx};
use crate::extract::util::{host, html_title, jstr, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Result};
use serde_json::Value;

const RESERVED: &[&str] = &[
    "api", "browse", "login", "signup", "register", "terms", "privacy", "contact", "about", "help", "faq", "blog", "shop",
    "affiliates", "models", "model", "tags", "tag", "search", "settings", "account", "messages", "favorites", "following",
    "videos", "video", "photos", "tokens", "buy-tokens", "legal", "2257", "dmca", "careers", "press", "sitemap", "static",
    "assets", "images", "media", "en", "es", "de", "fr", "it", "pt", "ru", "ja", "categories", "category", "female",
    "male", "couple", "trans", "home", "index", "go",
];

fn room(url: &str) -> Option<String> {
    if host(url) != "camsoda.com" {
        return None;
    }
    match path_parts(url).as_slice() {
        [r] if rx(r"^[\w-]+$").is_match(r) && !RESERVED.contains(&r.to_ascii_lowercase().as_str()) => Some(r.clone()),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    room(url).is_some()
}

fn hls_urls(d: &Value) -> Vec<String> {
    let (Some(name), Some(token)) = (jstr(d, &["stream_name"]), jstr(d, &["token"])) else { return Vec::new() };
    d["edge_servers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s.as_str())
        .map(|s| format!("https://{s}/{name}_v1/index.m3u8?token={}", crate::extract::util::enc(&token)))
        .collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = room(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let page = format!("https://www.camsoda.com/{id}");
    let guest = 10000 + (std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0) % 90000);
    let d = http
        .get_json(&format!("https://www.camsoda.com/api/v1/video/vtoken/{id}?username=guest_{guest}"), &[("Referer", &page)])
        .await
        .map_err(|e| match e.code {
            "NOT_FOUND" => ExtractError::unavailable(format!("CamSoda: no room {id}")),
            _ => e,
        })?;
    if !d.is_object() {
        return Err(ExtractError::unavailable("CamSoda: no stream configuration for this room"));
    }
    let status = jstr(&d, &["status"]).unwrap_or_default();
    if d["private_servers"].as_array().is_some_and(|a| !a.is_empty()) || status == "private" {
        return Err(ExtractError::unavailable(format!("CamSoda: {id} is in a private show")));
    }
    let urls = hls_urls(&d);
    if urls.is_empty() {
        return Err(ExtractError::new("NOT_LIVE", format!("CamSoda: {id} is offline now")));
    }
    // The first edge server that answers.
    let mut chosen = None;
    for u in &urls {
        if let Ok((_, body)) = http.get_text(u, &[("Referer", &page)]).await {
            if body.starts_with("#EXTM3U") {
                chosen = Some(u.clone());
                break;
            }
        }
    }
    let hls = chosen.ok_or_else(|| ExtractError::new("NOT_LIVE", format!("CamSoda: {id} has no active stream")))?;
    let title = match http.get_text(&page, &[]).await {
        Ok((_, html)) => html_title(&html).unwrap_or_else(|| id.clone()),
        Err(_) => id.clone(),
    };
    let mut m = media("Camsoda", &id, &title, &page);
    m.uploader = Some(id.clone());
    m.is_live = Some(true);
    m.age_limit = Some(18);
    m.formats = vec![Format::hls("hls", &hls)];
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rooms() {
        assert_eq!(room("https://www.camsoda.com/lizzhopf").as_deref(), Some("lizzhopf"));
        assert_eq!(room("https://www.camsoda.com/lila-ellis?x=1").as_deref(), Some("lila-ellis"));
        assert_eq!(room("https://www.camsoda.com/browse"), None);
        assert_eq!(room("https://www.camsoda.com/api/v1/video"), None);
    }

    #[test]
    fn urls() {
        let d = serde_json::json!({"edge_servers": ["e/edge4"], "stream_name": "cam_obs/x-flu", "token": "ab=="});
        assert_eq!(hls_urls(&d), vec!["https://e/edge4/cam_obs/x-flu_v1/index.m3u8?token=ab%3D%3D".to_string()]);
        assert!(hls_urls(&serde_json::json!({"edge_servers": [], "stream_name": "", "token": "t"})).is_empty());
    }
}
