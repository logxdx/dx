//! Parler posts (`parler.com/feed/<uuid>`) through the public parleys API: the post's video file, or the YouTube link
//! it shares (handed to dx's YouTube extractor).

use super::common::re;
use crate::extract::util::{date_from_unix, jnum, jstr, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;
use std::sync::OnceLock;

fn post_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?parler\.com/feed/([0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12})").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    post_id(url).is_some()
}

fn parse(data: &Value, id: &str, url: &str) -> Result<Extracted> {
    if let Some(link) = jstr(data, &["link"]).filter(|l| l.starts_with("http")) {
        return Ok(Extracted::Url { url: link });
    }
    let src = jstr(data, &["video", "videoSrc"]).ok_or_else(|| ExtractError::unavailable("Parler: this post has no video"))?;
    let ext = crate::extract::util::url_ext(&src).unwrap_or_else(|| "mp4".into());
    let ts = jstr(data, &["date_created"]).or_else(|| jstr(data, &["created_at"])).and_then(|t| unix_from_iso(&t));
    let title = jstr(data, &["title"]).map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).unwrap_or_else(|| format!("Parler video #{id}"));
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title,
        extractor: "Parler".into(),
        webpage_url: url.to_string(),
        description: jstr(data, &["body"]).map(|b| b.trim().to_string()).filter(|b| !b.is_empty()),
        uploader: jstr(data, &["user", "name"]).map(|n| n.trim().to_string()),
        uploader_id: jstr(data, &["user", "username"]),
        view_count: jnum(data, &["views"]).map(|n| n as u64),
        thumbnail: jstr(data, &["video", "thumbnailUrl"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        formats: vec![Format::http(&ext, &src, &ext)],
        ..Default::default()
    }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = post_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let v = http.get_json(&format!("https://api.parler.com/v0/public/parleys/{id}"), &[]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("Parler: no such post (removed, or the old public API is gone)"),
        _ => e,
    })?;
    parse(&v["data"], &id, url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_data() {
        assert_eq!(post_id("https://parler.com/feed/df79fdba-07cc-48fe-b085-3293897520d7").as_deref(), Some("df79fdba-07cc-48fe-b085-3293897520d7"));
        assert!(post_id("https://parler.com/feed/xyz").is_none());
        let d = serde_json::json!({"title": "", "video": {"videoSrc": "https://v/a.mp4"}, "user": {"name": " Tulsi Gabbard ", "username": "TulsiGabbard"}, "views": 5});
        let Extracted::Video(m) = parse(&d, "df79", "https://u").unwrap() else { panic!() };
        assert_eq!(m.title, "Parler video #df79");
        assert_eq!(m.uploader.as_deref(), Some("Tulsi Gabbard"));
        let y = serde_json::json!({"link": "https://www.youtube.com/watch?v=r5vkSaz8PxQ"});
        assert!(matches!(parse(&y, "f23b", "https://u").unwrap(), Extracted::Url { .. }));
    }
}
