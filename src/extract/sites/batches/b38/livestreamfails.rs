//! LIVESTREAMFAILS clips (yt-dlp's Livestreamfails): `livestreamfails.com/clip/<id>` and `/post/<id>`. yt-dlp asks
//! `api.livestreamfails.com/clip/<id>` (the clip's video and image ids on the site's CDN); that API is gone, so when it
//! does not answer the clip page's JSON-LD `VideoObject` gives the MP4 and the metadata. The rebuilt site also uses
//! short public ids (`/clip/wFthXlzklR8m/<slug>`), which are taken as well.

use super::common::{get_status, page, re};
use crate::extract::util::{date_from_unix, json_ld, jnum, jstr, meta, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;
use std::sync::OnceLock;

const SITE: &str = "LIVESTREAMFAILS";

fn clip_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    Some(re(&RE, r"^https?://(?:www\.)?livestreamfails\.com/(?:clip|post)/([0-9A-Za-z_-]+)").captures(url)?[1].to_string())
}

pub fn matches(url: &str) -> bool {
    clip_id(url).is_some()
}

fn from_api(id: &str, url: &str, d: &Value) -> Option<Media> {
    let video = jstr(d, &["videoId"])?;
    let ts = jstr(d, &["createdAt"]).and_then(|t| unix_from_iso(&t));
    Some(Media {
        id: id.to_string(),
        title: jstr(d, &["label"]).unwrap_or_else(|| id.to_string()),
        extractor: "Livestreamfails".into(),
        webpage_url: url.to_string(),
        uploader: jstr(d, &["streamer", "label"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jnum(d, &["duration"]),
        thumbnail: jstr(d, &["imageId"]).map(|i| format!("https://livestreamfails-image-prod.b-cdn.net/image/{i}")),
        formats: vec![Format::http("mp4", &format!("https://livestreamfails-video-prod.b-cdn.net/video/{video}"), "mp4")],
        ..Default::default()
    })
}

/// The streamer named in the page's description: `<title> (<streamer> playing <game>). ...`.
fn streamer(desc: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    Some(re(&RE, r"\(([^()\s]+) playing [^()]*\)\.").captures(desc)?[1].to_string())
}

fn from_page(id: &str, url: &str, html: &str) -> Option<Media> {
    let ld = json_ld(html).into_iter().find(|v| v["@type"] == "VideoObject")?;
    let src = jstr(&ld, &["contentUrl"]).or_else(|| meta(html, &["og:video:secure_url", "og:video"]))?;
    let desc = jstr(&ld, &["description"]);
    let ts = jstr(&ld, &["uploadDate"]).and_then(|t| unix_from_iso(&t));
    Some(Media {
        id: id.to_string(),
        title: jstr(&ld, &["name"]).or_else(|| meta(html, &["og:title"])).unwrap_or_else(|| id.to_string()),
        extractor: "Livestreamfails".into(),
        webpage_url: url.to_string(),
        uploader: desc.as_deref().and_then(streamer),
        description: desc,
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnail: jstr(&ld, &["thumbnailUrl", "0"]).or_else(|| jstr(&ld, &["thumbnailUrl"])).or_else(|| meta(html, &["og:image"])),
        formats: vec![Format::http("mp4", &src, "mp4")],
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = clip_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    if id.chars().all(|c| c.is_ascii_digit()) {
        if let Ok((200, _, body)) = get_status(http, &format!("https://api.livestreamfails.com/clip/{id}"), &[]).await {
            if let Some(m) = serde_json::from_str::<Value>(&body).ok().and_then(|d| from_api(&id, url, &d)) {
                return Ok(Extracted::Video(m));
            }
        }
    }
    let (final_url, html) = page(http, &format!("https://livestreamfails.com/clip/{id}"), SITE).await?;
    let m = from_page(&id, &final_url, &html).ok_or_else(|| ExtractError::unavailable(format!("{SITE}: no video on this clip page")))?;
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_parsing() {
        assert_eq!(clip_id("https://livestreamfails.com/clip/139200").as_deref(), Some("139200"));
        assert_eq!(clip_id("https://livestreamfails.com/post/139200").as_deref(), Some("139200"));
        assert_eq!(clip_id("https://livestreamfails.com/clip/wFthXlzklR8m/streamer-jumps-off-a-trampoline-at-full-speed").as_deref(), Some("wFthXlzklR8m"));
        assert!(!matches("https://livestreamfails.com/streamer/zaf9kD3-qxr6/paradeev1ch"));
        let api = serde_json::json!({"label":"Streamer jumps","videoId":"13f6.mp4","imageId":"38.png","createdAt":"2022-06-26T19:29:45.515Z","streamer":{"label":"paradeev1ch"}});
        let m = from_api("139200", "u", &api).unwrap();
        assert_eq!(m.formats[0].url, "https://livestreamfails-video-prod.b-cdn.net/video/13f6.mp4");
        assert_eq!((m.timestamp, m.uploader.as_deref()), (Some(1656271785), Some("paradeev1ch")));
        let html = r#"<script type="application/ld+json">{"@context":"https://schema.org","@type":"VideoObject","name":"Streamer jumps off a trampoline at full speed","description":"Streamer jumps off a trampoline at full speed (paradeev1ch playing Just Chatting). Watch the full Twitch clip on LIVESTREAMFAILS.","thumbnailUrl":["https://media-prod.livestreamfails.com/image/38.png"],"uploadDate":"2022-06-26T19:29:45.515Z","contentUrl":"https://livestreamfails-video-prod.b-cdn.net/video/13f6.mp4"}</script>"#;
        let m = from_page("139200", "u", html).unwrap();
        assert_eq!(m.title, "Streamer jumps off a trampoline at full speed");
        assert_eq!((m.uploader.as_deref(), m.timestamp, m.upload_date.as_deref()), (Some("paradeev1ch"), Some(1656271785), Some("20220626")));
        assert_eq!(m.thumbnail.as_deref(), Some("https://media-prod.livestreamfails.com/image/38.png"));
    }
}
