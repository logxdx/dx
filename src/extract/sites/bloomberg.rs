//! Bloomberg (and its Quicktake videos): video and article pages (`bloomberg.com/news/videos/...`,
//! `bloomberg.com/.../articles/...`) name a video id, and Bloomberg's embed API (`/multimedia/api/embed?id=`) lists
//! its HLS ladder, the source MP4, an MP3 of the sound and captions. A "robot check" (PerimeterX) answer is
//! `BLOCKED`.

use crate::extract::util::{date_from_unix, host, jnum, jstr, meta, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle, Thumbnail};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

pub fn matches(url: &str) -> bool {
    host(url) == "bloomberg.com" && path_parts(url).len() >= 2
}

fn is_robot_page(html: &str) -> bool {
    html.contains("px-captcha") || html.contains("Are you a robot?")
}

/// The page's video id (`bmmrId`, `videoId` — also inside the page's escaped React data — or `data-bmmrid`).
fn video_id(html: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r#"(?:["']bmmrId["']\s*:\s*|\bvideoId\s*:\s*|data-bmmrid=|\\"videoId\\":)\\?["']([^"'\\]+)\\?["']"#).unwrap()
    });
    re.captures(html).map(|c| c[1].to_string())
}

fn formats_from(embed: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    for s in embed["streams"].as_array().into_iter().flatten() {
        let Some(u) = s["url"].as_str().filter(|u| u.starts_with("http")) else { continue };
        // `TS` is HLS; the other muxing is Adobe HDS (Flash only).
        if s["muxing_format"].as_str() == Some("TS") || u.contains(".m3u8") {
            out.push(Format::hls(if out.is_empty() { "hls" } else { "hls-2" }, u));
        }
    }
    if let Some(u) = jstr(embed, &["sourceURL"]).filter(|u| u.starts_with("http")) {
        out.push(Format::http("source", &u, "mp4"));
    }
    if let Some(u) = jstr(embed, &["audioMp3Url"]).filter(|u| u.starts_with("http")) {
        out.push(Format::http("mp3", &u, "mp3").audio_only("mp3"));
    }
    out
}

fn media_from(embed: &Value, id: &str, page_url: &str, html: &str) -> Result<Media> {
    let formats = formats_from(embed);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Bloomberg: this video has no playable stream"));
    }
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    if let Some(c) = jstr(embed, &["captions"]).filter(|c| c.starts_with("http")) {
        let lang = jstr(embed, &["transcriptLanguage"]).unwrap_or_else(|| "en".into());
        subtitles.insert(lang, vec![Subtitle { url: c, ext: "dfxp".into(), name: None }]);
    }
    let page_title = meta(html, &["og:title"]).map(|t| t.trim_start_matches("Watch ").trim_end_matches(" - Bloomberg").trim_end_matches(": Video").to_string());
    let ts = jnum(embed, &["createdUnixUTC"]).map(|t| t as i64).filter(|t| *t > 0);
    let thumb = meta(html, &["og:image"]);
    Ok(Media {
        id: id.to_string(),
        title: jstr(embed, &["title"]).or(page_title).unwrap_or_else(|| id.to_string()),
        extractor: "bloomberg".into(),
        webpage_url: page_url.to_string(),
        description: jstr(embed, &["description"]).or_else(|| meta(html, &["og:description", "description"])),
        duration: jnum(embed, &["duration"]).map(|d| d / 1000.0).filter(|d| *d > 0.0),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        tags: embed["keywords"].as_array().map(|a| a.iter().filter_map(|k| k.as_str().map(str::to_string)).collect()).unwrap_or_default(),
        thumbnails: thumb.clone().map(|url| vec![Thumbnail { url, width: None, height: None }]).unwrap_or_default(),
        thumbnail: thumb,
        subtitles,
        formats,
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (page_url, html) = match http.get_text(url, &[]).await {
        Err(e) if e.code == "HTTP_FORBIDDEN" => return Err(ExtractError::blocked("www.bloomberg.com")),
        other => other?,
    };
    if is_robot_page(&html) {
        return Err(ExtractError::blocked("www.bloomberg.com"));
    }
    let Some(id) = video_id(&html) else {
        return super::generic::extract(http, &page_url).await;
    };
    let embed = http.get_json(&format!("https://www.bloomberg.com/multimedia/api/embed?id={id}"), &[]).await?;
    Ok(Extracted::Video(media_from(&embed, &id, &page_url, &html)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_embed_and_robot_page() {
        assert_eq!(video_id(r#"{"bmmrId":"W9QVyJT7Qf2ZFj3dzt6Kig"}"#).as_deref(), Some("W9QVyJT7Qf2ZFj3dzt6Kig"));
        assert_eq!(video_id(r#"<div data-bmmrid="abc123">"#).as_deref(), Some("abc123"));
        assert_eq!(
            video_id(r#"[\"$\",\"$L47\",null,{\"videoId\":\"57c70571-8331-4c76-8c70-48a2615af7f4\",\"durationMs\":247000"#).as_deref(),
            Some("57c70571-8331-4c76-8c70-48a2615af7f4")
        );
        assert!(is_robot_page("<title>Bloomberg - Are you a robot?</title>"));
        let e = serde_json::json!({"title": "Doomsday", "duration": "352350", "createdUnixUTC": "1797874627",
            "captions": "https://bbg/a.dfxp", "sourceURL": "https://bbg/a.mp4", "audioMp3Url": "https://bbg/a_audmp3.mp3",
            "streams": [{"url": "https://x/a.f4m", "muxing_format": "F4F"}, {"url": "https://www.bloomberg.com/media-manifest/videos/x.m3u8", "muxing_format": "TS"}]});
        let m = media_from(&e, "9970e89c", "https://www.bloomberg.com/news/videos/x", "").unwrap();
        assert_eq!(m.formats.iter().map(|f| f.format_id.as_str()).collect::<Vec<_>>(), vec!["hls", "source", "mp3"]);
        assert_eq!((m.title.as_str(), m.duration, m.upload_date.as_deref()), ("Doomsday", Some(352.35), Some("20261221")));
        assert_eq!(m.subtitles["en"][0].ext, "dfxp");
    }
}
