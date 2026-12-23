//! TMZ (any `tmz.com` page): the page's JSON-LD VideoObject (its MP4 or HLS), or else the YouTube video its player
//! cues or the tweet it embeds.

use crate::extract::util::{date_from_unix, html_unescape, json_ld, jstr, parse_duration, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

pub fn matches(url: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^https?://(?:www\.)?tmz\.com/").unwrap()).is_match(url)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (_, page) = http.get_text(url, &[]).await?;
    from_page(&page, url)
}

fn from_page(page: &str, url: &str) -> Result<Extracted> {
    let video = json_ld(page).into_iter().find(|v| jstr(v, &["@type"]).as_deref() == Some("VideoObject") && media_url(v).is_some());
    if let Some(v) = video {
        return Ok(Extracted::Video(media(&v, url)));
    }
    static CUE: OnceLock<Regex> = OnceLock::new();
    let cue = CUE.get_or_init(|| Regex::new(r#"\.cueVideoById\(\s*['"]([^'"]+)['"]"#).unwrap());
    if let Some(c) = cue.captures(page) {
        return Ok(Extracted::Url { url: format!("https://www.youtube.com/watch?v={}", &c[1]) });
    }
    static TWEET: OnceLock<Regex> = OnceLock::new();
    let tweet = TWEET.get_or_init(|| Regex::new(r#"(?s)<blockquote[^>]+class=["'][^"']*\btwitter-tweet\b[^"']*["'][^>]*>(.*?)</blockquote>"#).unwrap());
    static HREF: OnceLock<Regex> = OnceLock::new();
    let href = HREF.get_or_init(|| Regex::new(r#"<a[^>]+href=\s*["']([^"']*/status/[^"']*)["']"#).unwrap());
    if let Some(link) = tweet.captures(page).and_then(|b| href.captures(&b[1]).map(|h| html_unescape(&h[1]))) {
        return Ok(Extracted::Url { url: link });
    }
    Err(ExtractError::unavailable("TMZ: no video found on this page"))
}

fn media_url(v: &Value) -> Option<String> {
    jstr(v, &["contentUrl"]).or(jstr(v, &["url"]).filter(|u| u.contains(".mp4") || u.contains(".m3u8"))).filter(|u| u.starts_with("http"))
}

fn media(v: &Value, url: &str) -> Media {
    let src = media_url(v).unwrap_or_default();
    let f = if src.contains(".m3u8") { Format::hls("hls", &src) } else { Format::http("mp4", &src, "mp4") };
    let ts = jstr(v, &["uploadDate"]).or(jstr(v, &["datePublished"])).and_then(|t| unix_from_iso(&t));
    let thumb = jstr(v, &["thumbnailUrl"]).or(jstr(v, &["thumbnailUrl", "0"])).or(jstr(v, &["thumbnail", "url"]));
    Media {
        // yt-dlp names TMZ videos by their page link.
        id: url.to_string(),
        title: jstr(v, &["name"]).map(|t| html_unescape(&t)).unwrap_or_else(|| url.to_string()),
        extractor: "TMZ".into(),
        webpage_url: url.into(),
        description: jstr(v, &["description"]).map(|t| html_unescape(&t)),
        duration: jstr(v, &["duration"]).and_then(|d| parse_duration(&d)),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        uploader: jstr(v, &["author", "name"]),
        thumbnail: thumb,
        tags: v["keywords"].as_array().map(|a| a.iter().filter_map(|t| t.as_str().map(str::to_string)).collect()).unwrap_or_default(),
        formats: vec![f],
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages() {
        assert!(matches("http://www.tmz.com/videos/0-cegprt2p/"));
        assert!(matches("https://www.tmz.com/2020/11/05/gervonta-davis-car-crash-hit-and-run-police/"));
        assert!(!matches("https://tmz.example.com/"));
        let ld = r#"<script type="application/ld+json">{"@context":"https://schema.org","@type":"VideoObject","name":"No Charges Against Hillary Clinton? Harvey Says It Ain't Over Yet","duration":"PT12M52S","uploadDate":"2016-07-06T12:03:57-07:00","contentUrl":"https://ovp.tmz.com/video/a.mp4"}</script>"#;
        let Extracted::Video(m) = from_page(ld, "http://www.tmz.com/videos/0-cegprt2p/").unwrap() else { panic!() };
        assert_eq!((m.duration, m.upload_date.as_deref()), (Some(772.0), Some("20160706")));
        let yt = r#"<script>player.cueVideoById( "Dddb6IGe-ws" )</script>"#;
        assert!(matches!(from_page(yt, "u").unwrap(), Extracted::Url { url } if url.ends_with("v=Dddb6IGe-ws")));
        let tw = r#"<blockquote class="twitter-tweet"><p>x</p><a href="https://twitter.com/TheMacLife/status/1329450007125225473?ref_src=a">Nov 19</a></blockquote>"#;
        assert!(matches!(from_page(tw, "u").unwrap(), Extracted::Url { url } if url.contains("/status/1329450007125225473")));
    }
}
