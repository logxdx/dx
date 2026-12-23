//! SEN (Satellite Earth Network) videos (`sen.com/video/<uuid>`): the public content API gives the player's HLS link
//! (else the stream's usual place on `vod.sen.com`) and the details card's title, description and badges.

use super::common::re;
use crate::extract::util::jstr;
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;
use std::sync::OnceLock;

fn video_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?sen\.com/video/([0-9a-f-]+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// The page node `id` (`player`, `details`; now named `<video id>-player`, ...).
fn node<'a>(v: &'a Value, id: &str) -> Option<&'a Value> {
    let suffix = format!("-{id}");
    v["data"]["nodes"].as_array()?.iter().find(|n| n["id"].as_str().is_some_and(|i| i == id || i.ends_with(&suffix)))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let v = http.get_json(&format!("https://api.sen.com/content/public/video/{id}"), &[]).await?;
    let m3u8 = node(&v, "player")
        .and_then(|n| jstr(n, &["video", "url"]).or_else(|| jstr(n, &["content", "video", "url"])))
        .filter(|u| u.starts_with("http"))
        .unwrap_or_else(|| format!("https://vod.sen.com/videos/{id}/manifest.m3u8"));
    let details = node(&v, "details").map(|n| &n["content"]);
    let tags = details
        .and_then(|d| d["badges"].as_array())
        .map(|a| a.iter().filter_map(|b| b["text"].as_str().map(str::to_string)).collect())
        .unwrap_or_default();
    Ok(Extracted::Video(Media {
        title: details.and_then(|d| jstr(d, &["title", "text"])).unwrap_or_else(|| id.clone()),
        description: details.and_then(|d| jstr(d, &["descriptions", "0", "text"])),
        id,
        extractor: "sen".into(),
        webpage_url: url.to_string(),
        tags,
        thumbnail: jstr(&v, &["data", "metadata", "tags", "og:image"]),
        formats: vec![Format::hls("hls", &m3u8)],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_nodes() {
        assert_eq!(
            video_id("https://www.sen.com/video/eef46eb1-4d79-4e28-be9d-bd937767f8c4").as_deref(),
            Some("eef46eb1-4d79-4e28-be9d-bd937767f8c4")
        );
        assert!(!matches("https://www.sen.com/live"));
        let v: Value = serde_json::json!({"data":{"nodes":[{"id":"ab-player","content":{"video":{"url":"https://x/m.m3u8"}}},{"id":"ab-details","content":{"title":{"text":"T"}}}]}});
        assert_eq!(jstr(node(&v, "player").unwrap(), &["content", "video", "url"]).as_deref(), Some("https://x/m.m3u8"));
        assert_eq!(jstr(&node(&v, "details").unwrap()["content"], &["title", "text"]).as_deref(), Some("T"));
    }
}
