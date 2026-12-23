//! Match TV's live channel (`matchtv.ru/on-air`, `video.matchtv.ru/iframe/channel/106`): the HLS master its player
//! config names (`/feed/...` becomes `/media/....m3u8`).

use crate::extract::util::html_unescape;
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use regex::Regex;
use std::sync::OnceLock;

const IFRAME: &str = "https://video.matchtv.ru/iframe/channel/106";

pub fn matches(url: &str) -> bool {
    let Ok(u) = url::Url::parse(url) else { return false };
    if !matches!(u.scheme(), "http" | "https") {
        return false;
    }
    // yt-dlp's patterns allow nothing after the path but one slash, a query or a fragment.
    let path = u.path().strip_suffix('/').unwrap_or(u.path());
    match u.host_str().map(str::to_ascii_lowercase).as_deref() {
        Some("matchtv.ru") => path == "/on-air",
        Some("video.matchtv.ru") => path == "/iframe/channel/106",
        _ => false,
    }
}

/// The HLS master behind the iframe's `data-config="config=<feed url>?..."`.
fn stream_url(html: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"data-config="config=(https?://[^?"]+)[?"]"#).unwrap());
    let feed = html_unescape(&re.captures(html)?[1]);
    Some(format!("{}.m3u8", feed.replace("/feed/", "/media/")))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (_, html) = http.get_text(IFRAME, &[]).await?;
    let m3u8 = stream_url(&html).ok_or_else(|| ExtractError::unavailable("Match TV: the player gave no stream"))?;
    Ok(Extracted::Video(Media {
        id: "matchtv-live".into(),
        title: "Матч ТВ - Прямой эфир".into(),
        extractor: "MatchTV".into(),
        webpage_url: url.to_string(),
        is_live: Some(true),
        formats: vec![Format::hls("hls", &m3u8)],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert!(matches("http://matchtv.ru/on-air/"));
        assert!(matches("https://matchtv.ru/on-air"));
        assert!(matches("https://video.matchtv.ru/iframe/channel/106"));
        assert!(!matches("https://www.matchtv.ru/on-air/"));
        assert!(!matches("https://matchtv.ru/football"));
        assert!(!matches("https://video.matchtv.ru/iframe/channel/107"));
    }

    #[test]
    fn config() {
        let html = r#"<div data-config="config=https://bl.video.matchtv.ru/feed/start/ch_a/17_8/75d/1798045200?sr%3D14"></div>"#;
        assert_eq!(stream_url(html).as_deref(), Some("https://bl.video.matchtv.ru/media/start/ch_a/17_8/75d/1798045200.m3u8"));
    }
}
