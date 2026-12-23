//! DrTalks (`drtalks.com/videos/<slug>`): yt-dlp read a Brightcove link from the page's Next.js data; the site now
//! streams from Bunny Stream and states the HLS link in its JSON-LD `VideoObject` (`contentUrl`) and the
//! `twitter:player:stream` meta. Both shapes are read: a Brightcove link is handed to dx's Brightcove extractor.

use super::common::{next_data, re};
use crate::extract::util::{date_from_iso, html_unescape, json_ld, jstr, meta, parse_duration, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;
use std::sync::OnceLock;

fn slug(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?drtalks\.com/videos/([\w-]+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    slug(url).is_some()
}

fn video_object(html: &str) -> Option<Value> {
    json_ld(html).into_iter().find(|o| o["@type"].as_str() == Some("VideoObject"))
}

fn media_from(html: &str, slug: &str, url: &str) -> Option<Media> {
    let vo = video_object(html).unwrap_or(Value::Null);
    let src = jstr(&vo, &["contentUrl"]).or_else(|| meta(html, &["twitter:player:stream"]))?;
    let ts = jstr(&vo, &["uploadDate"]).and_then(|d| unix_from_iso(&d));
    Some(Media {
        id: slug.to_string(),
        title: jstr(&vo, &["name"]).map(|t| html_unescape(&t)).or_else(|| meta(html, &["og:title"])).unwrap_or_else(|| slug.to_string()),
        extractor: "DrTalks".into(),
        webpage_url: url.to_string(),
        description: jstr(&vo, &["description"]).or_else(|| meta(html, &["og:description", "description"])),
        duration: jstr(&vo, &["duration"]).and_then(|d| parse_duration(&d)),
        timestamp: ts,
        upload_date: jstr(&vo, &["uploadDate"]).and_then(|d| date_from_iso(&d)),
        thumbnail: jstr(&vo, &["thumbnailUrl"]).or_else(|| jstr(&vo, &["thumbnailUrl", "0"])).or_else(|| meta(html, &["og:image"])),
        formats: vec![Format::hls("hls", &src)],
        http_headers: [("Referer".to_string(), "https://drtalks.com/".to_string())].into(),
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let s = slug(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(url, &[]).await?;
    if let Some(bc) = next_data(&html).and_then(|n| jstr(&n, &["props", "pageProps", "data", "video", "videos", "brightcoveVideoLink"])) {
        return Ok(Extracted::Url { url: bc });
    }
    let m = media_from(&html, &s, url).ok_or_else(|| ExtractError::unavailable("DrTalks: no video on this page"))?;
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_page() {
        assert_eq!(slug("https://drtalks.com/videos/six-pillars-of-resilience-tools-for-managing-stress-and-flourishing/").as_deref(), Some("six-pillars-of-resilience-tools-for-managing-stress-and-flourishing"));
        assert!(!matches("https://drtalks.com/"));
        let html = r#"<script type="application/ld+json">{"@context":"https://schema.org","@graph":[{"@type":"VideoObject","name":"Six Pillars of Resilience","uploadDate":"2024-12-18","duration":"PT46M40S","contentUrl":"https://vz-c6.b-cdn.net/79f2/playlist.m3u8"}]}</script>"#;
        let m = media_from(html, "six", "u").unwrap();
        assert_eq!(m.title, "Six Pillars of Resilience");
        assert_eq!(m.duration, Some(2800.0));
        assert_eq!(m.upload_date.as_deref(), Some("20241218"));
        assert_eq!(m.formats[0].url, "https://vz-c6.b-cdn.net/79f2/playlist.m3u8");
    }
}
