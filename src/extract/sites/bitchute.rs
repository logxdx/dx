//! BitChute videos (`bitchute.com/video/<id>`, `/embed/<id>`) through its web API: the MP4 (or a live HLS) and the
//! video's metadata.

use crate::extract::util::{date_from_unix, host, jstr, ju64, parse_duration, path_parts, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::json;

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn video_id(url: &str) -> Option<String> {
    if !matches!(host(url).as_str(), "bitchute.com" | "old.bitchute.com") {
        return None;
    }
    match path_parts(url).as_slice() {
        [kind, id, ..] if (kind == "video" || kind == "embed") && id.len() >= 6 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') => Some(id.clone()),
        _ => None,
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let body = json!({"video_id": id});
    let h = [("Accept", "application/json")];
    let media = http.post_json("https://api.bitchute.com/api/beta/video/media", &body, &h).await.map_err(|e| match e.code {
        "HTTP_FORBIDDEN" => ExtractError::new("GEO_BLOCKED", "BitChute: this video is blocked in your country (try --proxy)"),
        "NOT_FOUND" => ExtractError::unavailable("BitChute: video not found or removed"),
        _ => e,
    })?;
    let src = jstr(&media, &["media_url"]).ok_or_else(|| ExtractError::unavailable("BitChute gave no video link"))?;
    let f = if src.contains(".m3u8") { Format::hls("hls", &src) } else { Format::http("mp4", &src, "mp4") };
    let v = http.post_json("https://api.bitchute.com/api/beta/video", &body, &h).await.unwrap_or_default();
    let ts = jstr(&v, &["date_published"]).and_then(|t| unix_from_iso(&t));
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(&v, &["video_name"]).unwrap_or_else(|| id.clone()),
        extractor: "bitchute".into(),
        webpage_url: format!("https://www.bitchute.com/video/{id}/"),
        description: jstr(&v, &["description"]),
        uploader: jstr(&v, &["channel", "channel_name"]),
        uploader_id: jstr(&v, &["profile_id"]),
        channel: jstr(&v, &["channel", "channel_name"]),
        channel_id: jstr(&v, &["channel", "channel_id"]),
        duration: jstr(&v, &["duration"]).and_then(|d| parse_duration(&d)),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        view_count: ju64(&v, &["view_count"]),
        is_live: jstr(&v, &["state_id"]).map(|s| s == "live"),
        thumbnail: jstr(&v, &["thumbnail_url"]),
        tags: v["hashtags"].as_array().map(|a| a.iter().filter_map(|t| t.as_str().map(str::to_string)).collect()).unwrap_or_default(),
        formats: vec![f],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn ids() {
        assert_eq!(super::video_id("https://www.bitchute.com/video/UGlrF9o9b-Q/").as_deref(), Some("UGlrF9o9b-Q"));
        assert_eq!(super::video_id("https://www.bitchute.com/embed/lbb5G1hjPhw/").as_deref(), Some("lbb5G1hjPhw"));
        assert_eq!(super::video_id("https://www.bitchute.com/channel/bitchute/"), None);
    }
}
