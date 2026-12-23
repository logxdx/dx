//! Newsy stories (`newsy.com/stories/<slug>`), which now redirect to Scripps News: the page's video player data (the
//! old `data-video-player` object, or the Scripps playlist item's `data-m3u8`/`data-mp4`) with the article's JSON-LD
//! for the description and date.

use super::common::{attrs, js_to_json, media, rx, search};
use crate::extract::util::{date_from_unix, json_ld, jstr, ju64, meta, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Result};
use serde_json::Value;

fn slug(url: &str) -> Option<String> {
    search(url, &[r"^https?://(?:www\.)?newsy\.com/stories/([^/?#$&]+)"])
}

pub fn matches(url: &str) -> bool {
    slug(url).is_some()
}

/// The first Scripps playlist item's attributes (`data-m3u8`, `data-mp4`, `data-video-title`, ...).
fn playlist_item(page: &str) -> Option<std::collections::BTreeMap<String, String>> {
    let tag = rx(r#"(?is)<div\b[^>]*\bclass="PlaylistItem\b[^>]*>"#).find(page)?;
    let a = attrs(tag.as_str());
    (a.contains_key("data-m3u8") || a.contains_key("data-mp4")).then_some(a)
}

/// The JSON-LD article (or video) object of the page.
fn article(page: &str) -> Option<Value> {
    json_ld(page).into_iter().find(|v| {
        matches!(v["@type"].as_str(), Some("NewsArticle" | "Article" | "VideoObject" | "ReportageNewsArticle"))
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let display_id = slug(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (final_url, page) = http.get_text(url, &[]).await?;
    let ld = article(&page).unwrap_or(Value::Null);
    let old = search(&page, &[r#"data-video-player\s?=\s?"(\{[^"]+\})">"#])
        .and_then(|s| serde_json::from_str::<Value>(&js_to_json(&crate::extract::util::html_unescape(&s))).ok());
    let (id, title, formats, duration) = if let Some(d) = old.as_ref().filter(|d| d["stream"].is_string()) {
        let id = jstr(d, &["id"]).unwrap_or_else(|| display_id.clone());
        let f = vec![Format::hls("hls", &jstr(d, &["stream"]).unwrap_or_default())];
        (id, jstr(d, &["headline"]), f, ju64(d, &["duration"]).map(|x| x as f64))
    } else if let Some(a) = playlist_item(&page) {
        let mut f = Vec::new();
        if let Some(u) = a.get("data-m3u8").filter(|u| u.starts_with("http")) {
            f.push(Format::hls("hls", u));
        }
        if let Some(u) = a.get("data-mp4").filter(|u| u.starts_with("http")) {
            f.push(Format::http("mp4", u, "mp4"));
        }
        let id = a.get("data-verizon-id").filter(|s| !s.is_empty()).cloned().unwrap_or_else(|| display_id.clone());
        (id, a.get("data-video-title").filter(|s| !s.is_empty()).cloned(), f, None)
    } else {
        return Err(ExtractError::unavailable("Newsy: no video on this story"));
    };
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Newsy: no video on this story"));
    }
    let title = title.or_else(|| jstr(&ld, &["headline"])).or_else(|| meta(&page, &["og:title"])).unwrap_or_else(|| display_id.clone());
    let mut m = media("Newsy", &id, &title, &final_url);
    m.formats = formats;
    m.duration = duration;
    m.description = jstr(&ld, &["description"]).or_else(|| meta(&page, &["og:description", "description"]));
    m.timestamp = jstr(&ld, &["datePublished"]).and_then(|t| unix_from_iso(&t));
    m.upload_date = m.timestamp.map(date_from_unix);
    m.thumbnail = playlist_item(&page).and_then(|a| a.get("data-thumbnailurl").cloned()).or_else(|| meta(&page, &["og:image"]));
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_items() {
        assert_eq!(slug("https://www.newsy.com/stories/nft-trend-leads-to-fraudulent-art-auctions/").as_deref(), Some("nft-trend-leads-to-fraudulent-art-auctions"));
        assert!(slug("https://www.newsy.com/").is_none());
        let p = r#"<div class="PlaylistItem WheelItemVideo"
            data-video-title="NFT Art" data-m3u8="https://content.uplynk.com/89b.m3u8" data-mp4="https://cf/x_h.mp4" data-verizon-id="89b">"#;
        let a = playlist_item(p).unwrap();
        assert_eq!(a["data-video-title"], "NFT Art");
        assert_eq!(a["data-verizon-id"], "89b");
    }
}
