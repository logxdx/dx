//! GodResource (`new.godresource.com/video/<key>`): the streams API names the video's HLS playlist or MP4 file, its
//! channel and its dates. Untitled streams get yt-dlp's `GodResource video #<key>` title.

use super::common::re;
use crate::extract::util::{date_from_unix, jstr, ju64, unix_from_iso, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;
use std::sync::OnceLock;

fn video_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://new\.godresource\.com/video/(\w+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn media(id: String, d: &Value, url: &str) -> Result<Media> {
    let link = jstr(d, &["streamUrl"]).ok_or_else(|| ExtractError::unavailable("GodResource: video not found"))?;
    let formats = match url_ext(&link).as_deref() {
        Some("m3u8") => vec![Format::hls("hls", &link)],
        Some("mp4") => vec![Format::http("mp4", &link, "mp4")],
        other => return Err(ExtractError::parse(format!("GodResource: unexpected video format {}", other.unwrap_or("(none)")))),
    };
    let timestamp = jstr(d, &["streamDateCreated"]).and_then(|t| unix_from_iso(&t));
    let channel_id = match &d["channelId"] {
        Value::Number(n) => Some(n.to_string()),
        Value::String(s) => Some(s.clone()),
        _ => None,
    };
    Ok(Media {
        title: jstr(d, &["title"]).filter(|t| !t.is_empty()).unwrap_or_else(|| format!("GodResource video #{id}")),
        extractor: "GodResource".into(),
        webpage_url: url.to_string(),
        thumbnail: jstr(d, &["thumbnail"]).filter(|t| t.starts_with("http")),
        view_count: ju64(d, &["views"]),
        channel: jstr(d, &["channelName"]),
        channel_id,
        timestamp,
        upload_date: timestamp.map(date_from_unix),
        is_live: Some(d["isLive"].as_bool().unwrap_or(false)),
        formats,
        id,
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let d = http.get_json(&format!("https://api.godresource.com/api/Streams/{id}"), &[]).await?;
    Ok(Extracted::Video(media(id, &d, url)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls_and_parse() {
        assert_eq!(video_id("https://new.godresource.com/video/01DXmBbQv_X").as_deref(), Some("01DXmBbQv_X"));
        assert!(!matches("https://godresource.com/video/A01mTKjyf6w"));
        let d = json!({"channelId": 5, "channelName": "Stedfast Baptist Church", "streamUrl": "https://cdn/x/index.m3u8",
            "title": null, "streamDateCreated": "2024-03-20T23:51:06Z", "views": 10});
        let m = media("A01mTKjyf6w".into(), &d, "u").unwrap();
        assert_eq!(m.title, "GodResource video #A01mTKjyf6w");
        assert_eq!(m.channel_id.as_deref(), Some("5"));
        assert_eq!(m.timestamp, Some(1710978666));
        assert_eq!(m.upload_date.as_deref(), Some("20240320"));
        assert!(media("x".into(), &json!({"streamUrl": "https://cdn/x.webm"}), "u").is_err());
    }
}
