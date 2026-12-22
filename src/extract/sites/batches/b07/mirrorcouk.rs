//! The Mirror (`mirror.co.uk/<section>/.../<slug>-<n>`): the article's lead video. Current pages describe it as a
//! schema.org `VideoObject` (an HLS stream on the Primis player's CDN); older ones carried a JW Player media id in a
//! `json-placeholder` block, handed to dx's JW extractor. The Mirror answers a browser User-Agent from a non-browser
//! client with an empty challenge, so dx asks as `dx/<version>`.

use super::common::{jw_media, page, DX_UA};
use crate::extract::util::{date_from_unix, html_unescape, jstr, json_after, json_ld, path_parts, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

pub fn matches(url: &str) -> bool {
    article_id(url).is_some()
}

fn article_id(url: &str) -> Option<String> {
    if crate::extract::util::host(url) != "mirror.co.uk" {
        return None;
    }
    let p = path_parts(url);
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^[\w-]+-(\d+)$").unwrap());
    re.captures(p.last()?).map(|c| c[1].to_string())
}

/// `P0Y0M0DT0H0M58S` and `PT58S` in seconds.
fn iso_duration(s: &str) -> Option<f64> {
    let t = s.split_once('T').map(|(_, t)| format!("PT{t}")).unwrap_or_else(|| s.to_string());
    crate::extract::util::parse_duration(&t)
}

/// The lead `VideoObject` of the page's JSON-LD (on its own, or as an article's `video`).
fn video_object(html: &str) -> Option<Value> {
    for item in json_ld(html) {
        let is_video = |v: &Value| jstr(v, &["@type"]).as_deref() == Some("VideoObject") && jstr(v, &["contentUrl"]).is_some();
        if is_video(&item) {
            return Some(item);
        }
        let nested = match &item["video"] {
            Value::Array(a) => a.iter().find(|v| is_video(v)).cloned(),
            v if is_video(v) => Some(v.clone()),
            _ => None,
        };
        if nested.is_some() {
            return nested;
        }
    }
    None
}

/// The JW media id in the older `<div class="json-placeholder" data-json="...">` block.
fn jw_id(html: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"div\s+class="json-placeholder"\s+data-json="([^"]+)""#).unwrap());
    for c in re.captures_iter(html) {
        let v: Value = serde_json::from_str(&html_unescape(&c[1])).ok()?;
        if let Some(id) = jstr(&v, &["videoData", "videoId"]) {
            return Some(id);
        }
    }
    json_after(html, "\"videoData\":").and_then(|v| jstr(&v, &["videoId"])).filter(|id| id.len() == 8)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = article_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page_url, html) = page(http, url, "The Mirror", &[("User-Agent", DX_UA)]).await?;
    if let Some(jw) = jw_id(&html) {
        return Ok(Extracted::Video(jw_media(http, &jw, "mirrorcouk", &page_url).await?));
    }
    let v = video_object(&html).ok_or_else(|| ExtractError::unavailable("The Mirror: no video in this article"))?;
    let stream = jstr(&v, &["contentUrl"]).unwrap_or_default();
    let format = if stream.contains(".m3u8") { Format::hls("hls", &stream) } else { Format::http("http", &stream, "mp4") };
    let ts = jstr(&v, &["uploadDate"]).or_else(|| jstr(&v, &["datePublished"])).and_then(|d| unix_from_iso(&d));
    Ok(Extracted::Video(Media {
        id,
        title: jstr(&v, &["name"]).map(|t| html_unescape(&t)).unwrap_or_default(),
        extractor: "mirrorcouk".into(),
        webpage_url: page_url,
        description: jstr(&v, &["description"]),
        thumbnail: jstr(&v, &["thumbnailUrl"]),
        duration: jstr(&v, &["duration"]).and_then(|d| iso_duration(&d)),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        formats: vec![format],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(article_id("https://www.mirror.co.uk/tv/tv-news/love-island-fans-baffled-after-27163139").as_deref(), Some("27163139"));
        assert_eq!(article_id("https://www.mirror.co.uk/3am/celebrity-news/michael-jacksons-son-blankets-new-25344890").as_deref(), Some("25344890"));
        assert!(article_id("https://www.mirror.co.uk/news/").is_none());
        assert!(article_id("https://www.example.co.uk/tv/x-27163139").is_none());
    }

    #[test]
    fn page_data() {
        let html = r#"<script type="application/ld+json">{"@type":"NewsArticle","video":[{"@type":"VideoObject","name":"Love Island: Gemma Owen enters the villa","duration":"P0Y0M0DT0H0M58S",
            "contentUrl":"https://video.primis.tech/uploads/x/vid.mp4/chunklist_440.m3u8","uploadDate":"2022-06-06T20:56:05Z"}]}</script>"#;
        let v = video_object(html).unwrap();
        assert_eq!(jstr(&v, &["name"]).as_deref(), Some("Love Island: Gemma Owen enters the villa"));
        assert_eq!(iso_duration("P0Y0M0DT0H0M58S"), Some(58.0));
        assert_eq!(iso_duration("PT1M5S"), Some(65.0));
        assert_eq!(jw_id(r#"<div class="json-placeholder" data-json="{&quot;videoData&quot;:{&quot;videoId&quot;:&quot;voyyS7SV&quot;}}"></div>"#).as_deref(), Some("voyyS7SV"));
    }
}
