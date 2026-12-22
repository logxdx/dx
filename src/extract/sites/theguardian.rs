//! The Guardian: video pages (`theguardian.com/<section>/video/YYYY/mon/DD/<slug>`), whose player is a YouTube video
//! (handed to the YouTube extractor); podcast episodes (`/<section>/audio/YYYY/mon/DD/<slug>`), an MP3 on the
//! Guardian's CDN; and podcast series (`/<section>/series/<name>`), read from the series' RSS feed.
//!
//! The Guardian's CDN refuses a browser User-Agent that comes without a browser's TLS handshake, and serves clients
//! that name themselves; dx asks for these pages as `dx/<version>`.

use crate::extract::sites::feed;
use crate::extract::util::{date_from_unix, host, html_unescape, meta, path_parts, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};
use regex::Regex;
use std::sync::OnceLock;

const UA: &str = concat!("dx/", env!("CARGO_PKG_VERSION"));

enum Page {
    Video,
    Audio,
    Series(String),
}

fn page(url: &str) -> Option<Page> {
    if host(url) != "theguardian.com" {
        return None;
    }
    let p = path_parts(url);
    let dated = |i: usize| p.len() == i + 5 && p[i + 1].len() == 4 && p[i + 1].chars().all(|c| c.is_ascii_digit());
    match p.get(1).map(String::as_str) {
        Some("video") if dated(1) => Some(Page::Video),
        Some("audio") if dated(1) => Some(Page::Audio),
        Some("series") if p.len() == 3 => Some(Page::Series(format!("https://www.theguardian.com/{}/series/{}/podcast.xml", p[0], p[2]))),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    page(url).is_some()
}

/// The YouTube id of a video page's main player (its first YouTube media atom).
fn youtube_atom(html: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r#"(?:youtube-overlay-|assetId(?:&quot;|\\?")\s*:\s*(?:&quot;|\\?"))([A-Za-z0-9_-]{11})\b"#).unwrap()
    });
    re.captures(html).map(|c| c[1].to_string())
}

/// The MP3 of an episode page's player.
fn audio_src(html: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"<audio\b[^>]*>\s*<source\s+src="(https://[^"]+)""#).unwrap());
    re.captures(html).map(|c| html_unescape(&c[1]))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let kind = page(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let ua = [("User-Agent", UA)];
    if let Page::Series(feed_url) = kind {
        let (_, body) = http.get_text(&feed_url, &ua).await?;
        return feed::from_text(&feed_url, &body)
            .map(|e| match e {
                Extracted::Playlist(mut p) => {
                    p.extractor = "theguardian:podcast".into();
                    p.id = path_parts(url).last().cloned().unwrap_or(p.id);
                    p.webpage_url = url.to_string();
                    Extracted::Playlist(p)
                }
                other => other,
            })
            .ok_or_else(|| ExtractError::parse("The Guardian: the series feed isn't RSS"));
    }
    let (page_url, html) = http.get_text(url, &ua).await?;
    if let Page::Video = kind {
        return match youtube_atom(&html) {
            Some(id) => Ok(Extracted::Url { url: format!("https://www.youtube.com/watch?v={id}") }),
            None => super::generic::extract(http, &page_url).await,
        };
    }
    let src = audio_src(&html).ok_or_else(|| ExtractError::unavailable("The Guardian: no audio on this page"))?;
    let ts = meta(&html, &["article:published_time"]).and_then(|t| unix_from_iso(&t));
    let thumb = meta(&html, &["og:image"]);
    let id = path_parts(&page_url).last().cloned().unwrap_or_default();
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: meta(&html, &["og:title"]).unwrap_or(id),
        extractor: "theguardian:podcast".into(),
        webpage_url: page_url,
        description: meta(&html, &["og:description", "description"]),
        uploader: meta(&html, &["author"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnails: thumb.clone().map(|url| vec![Thumbnail { url, width: None, height: None }]).unwrap_or_default(),
        thumbnail: thumb,
        formats: vec![Format::http("mp3", &src, "mp3").audio_only("mp3")],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_atoms_and_audio() {
        assert!(matches!(page("https://www.theguardian.com/australia-news/video/2026/dec/21/jess-have-a-heart-video-ntwnfb"), Some(Page::Video)));
        assert!(matches!(page("https://www.theguardian.com/news/audio/2026/dec/21/best-worst-of-film-tv-music-2026-podcast"), Some(Page::Audio)));
        assert!(matches!(page("https://www.theguardian.com/news/series/todayinfocus"),
            Some(Page::Series(f)) if f == "https://www.theguardian.com/news/series/todayinfocus/podcast.xml"));
        assert!(page("https://www.theguardian.com/world/2026/dec/21/some-article").is_none());
        let html = r#"<gu-island props="{&quot;assetId&quot;:&quot;Dzwe0ITv66E&quot;}"></gu-island><div id="youtube-overlay-Dzwe0ITv66E-0">"#;
        assert_eq!(youtube_atom(html).as_deref(), Some("Dzwe0ITv66E"));
        let html = r#"<audio data-media-id="gu-audio-1" preload="none"><source src="https://audio.guim.co.uk/2026/12/19-74834-x.mp3" type="audio/mpeg"/>"#;
        assert_eq!(audio_src(html).as_deref(), Some("https://audio.guim.co.uk/2026/12/19-74834-x.mp3"));
    }
}
