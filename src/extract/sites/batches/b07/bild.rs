//! Bild.de videos (`bild.de/video/clip/<section>/<slug>-<n>.bild.html`, and the newer `bild.de/video/.../<slug>-<hex id>`
//! links): the player's sources (an MP4 and an HLS ladder) from the page's `sourceConfig`, with the old
//! `,view=json.bild.html` clip feed as a fallback. BILDplus videos answer LOGIN_REQUIRED without a subscriber's cookies.

use super::common::page;
use crate::extract::util::{html_unescape, json_ld, jstr, meta, parse_duration, path_parts, unix_from_iso, date_from_unix};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// The clip number (`...-85158620.bild.html`) or, on new links, the 24-hex content id.
fn video_id(url: &str) -> Option<String> {
    if crate::extract::util::host(url) != "bild.de" {
        return None;
    }
    let p = path_parts(url);
    let last = p.last()?;
    static OLD: OnceLock<Regex> = OnceLock::new();
    static NEW: OnceLock<Regex> = OnceLock::new();
    let old = OLD.get_or_init(|| Regex::new(r"^[^/]+-(\d+)(?:,auto=true)?\.bild\.html$").unwrap());
    if p.len() >= 2 {
        if let Some(c) = old.captures(last) {
            return Some(c[1].to_string());
        }
    }
    let new = NEW.get_or_init(|| Regex::new(r"^[^/]+-([0-9a-f]{24})$").unwrap());
    if p.first().map(String::as_str) == Some("video") && p.len() >= 2 {
        return new.captures(last).map(|c| c[1].to_string());
    }
    None
}

fn source_formats(cfg: &Value) -> Vec<Format> {
    let mut formats = Vec::new();
    for s in cfg["progressive"].as_array().into_iter().flatten() {
        if let Some(u) = jstr(s, &["url"]) {
            formats.push(Format::http("http-mp4", &u, "mp4"));
        }
    }
    if let Some(h) = jstr(cfg, &["hls"]) {
        formats.push(Format::hls("hls", &h));
    }
    formats
}

/// The old clip feed: `clipList[0].srces[]` with `type` and `src`.
fn feed_formats(v: &Value) -> Vec<Format> {
    let mut formats = Vec::new();
    for s in v["clipList"][0]["srces"].as_array().into_iter().flatten() {
        let Some(src) = jstr(s, &["src"]) else { continue };
        match jstr(s, &["type"]).as_deref() {
            Some("application/x-mpegURL") => formats.push(Format::hls("hls", &src)),
            Some("video/mp4") => formats.push(Format::http("http-mp4", &src, "mp4")),
            _ => {}
        }
    }
    formats
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page_url, html) = page(http, url, "Bild.de", &[]).await?;
    static CFG: OnceLock<Regex> = OnceLock::new();
    let cfg_re = CFG.get_or_init(|| Regex::new(r#""sourceConfig"\s*:"#).unwrap());
    let mut formats = crate::extract::util::json_after_re(&html, cfg_re).map(|c| source_formats(&c)).unwrap_or_default();
    let ld = json_ld(&html).into_iter().find(|v| jstr(v, &["@type"]).as_deref() == Some("VideoObject"));
    let mut title = ld.as_ref().and_then(|v| jstr(v, &["name"])).or_else(|| meta(&html, &["og:title"]));
    let mut description = ld.as_ref().and_then(|v| jstr(v, &["description"])).or_else(|| meta(&html, &["og:description"]));
    let mut thumbnail = ld.as_ref().and_then(|v| jstr(v, &["thumbnailUrl"])).or_else(|| meta(&html, &["og:image"]));
    let mut duration = ld.as_ref().and_then(|v| jstr(v, &["duration"])).and_then(|d| parse_duration(&d));
    let timestamp = ld.as_ref().and_then(|v| jstr(v, &["uploadDate"])).and_then(|d| unix_from_iso(&d));
    if formats.is_empty() && url.contains(".bild.html") {
        // Older pages: the clip feed next to the page.
        let feed_url = format!("{},view=json.bild.html", url.split(".bild.html").next().unwrap_or(url));
        if let Ok(v) = http.get_json(&feed_url, &[]).await {
            formats = feed_formats(&v);
            title = jstr(&v, &["title"]).map(|t| html_unescape(&t).trim().to_string()).or(title);
            description = jstr(&v, &["description"]).map(|d| html_unescape(&d)).or(description);
            thumbnail = jstr(&v, &["poster"]).or(thumbnail);
            duration = v["durationSec"].as_f64().or(duration);
        }
    }
    if formats.is_empty() {
        if html.contains("isPremium=true") || html.contains(r#""documentVariant":"plus""#) {
            return Err(ExtractError::login("Bild.de: this is a BILDplus video; pass a subscriber's --cookies"));
        }
        return Err(ExtractError::unavailable("Bild.de: no video on this page"));
    }
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: title.unwrap_or(id),
        extractor: "bild".into(),
        webpage_url: page_url,
        description,
        thumbnail,
        duration,
        timestamp,
        upload_date: timestamp.map(date_from_unix),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(video_id("http://www.bild.de/video/clip/apple-ipad-air/das-koennen-die-neuen-ipads-38184146.bild.html").as_deref(), Some("38184146"));
        assert_eq!(
            video_id("https://www.bild.de/video/clip/news-ausland/deftiger-abgang-vom-10m-turm-bademeister-sorgt-fuer-skandal-85158620,auto=true.bild.html").as_deref(),
            Some("85158620")
        );
        assert_eq!(video_id("https://www.bild.de/video/clip/news/mega-mosaik-6b2a706585328b2dcf4eab8d").as_deref(), Some("6b2a706585328b2dcf4eab8d"));
        assert!(video_id("https://www.bild.de/news/ausland/mega-mosaik-6b2a706585328b2dcf4eab8d").is_none());
        assert!(video_id("https://www.bild.de/").is_none());
        assert!(video_id("https://www.example.de/video/clip/x/y-1.bild.html").is_none());
    }

    #[test]
    fn sources() {
        let cfg: Value = serde_json::from_str(r#"{"progressive":[{"url":"https://hds.ak.token.bild.de/x,delivery=pmd","type":"video/mp4"}],"hls":"https://hds.ak.token.bild.de/x,delivery=hls"}"#).unwrap();
        let f = source_formats(&cfg);
        assert_eq!(f.len(), 2);
        assert_eq!(f[1].format_id, "hls");
        let feed: Value = serde_json::from_str(r#"{"clipList":[{"srces":[{"type":"video/mp4","src":"https://a/b.mp4"},{"type":"application/x-mpegURL","src":"https://a/b.m3u8"},{"type":"x"}]}]}"#).unwrap();
        assert_eq!(feed_formats(&feed).len(), 2);
    }
}
