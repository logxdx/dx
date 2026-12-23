//! CRTVG, Galician public television (`crtvg.es/tvg/a-carta/<slug>`): the page's `var url = '...'` stream base, played
//! as its HLS playlist and DASH manifest.

use super::common::cap;
use crate::extract::util::meta;
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

fn video_id(url: &str) -> Option<String> {
    cap(r"^https?://(?:www\.)?crtvg\.es/tvg/a-carta/([^/#?]+)", url, "")
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn stream_base(html: &str) -> Option<String> {
    cap(r#"var\s+url\s*=\s*["']([^"']+)"#, html, "").map(|u| u.trim_end_matches('/').to_string())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(url, &[]).await?;
    let base = stream_base(&html).ok_or_else(|| ExtractError::unavailable("CRTVG: no video on this page"))?;
    let title = meta(&html, &["og:title", "twitter:title"]).map(|t| t.trim_end_matches(" | CRTVG").to_string());
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: title.unwrap_or(id),
        extractor: "Crtvg".into(),
        webpage_url: url.to_string(),
        description: meta(&html, &["description"]),
        thumbnail: meta(&html, &["og:image", "twitter:image"]),
        formats: vec![Format::hls("hls", &format!("{base}/playlist.m3u8")), Format::dash("dash", &format!("{base}/manifest.mpd"))],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(video_id("https://www.crtvg.es/tvg/a-carta/os-caimans-do-tea-5839623").as_deref(), Some("os-caimans-do-tea-5839623"));
        assert_eq!(video_id("https://www.crtvg.es/tvg/a-carta/a-parabolica-love-story").as_deref(), Some("a-parabolica-love-story"));
        assert!(!matches("https://www.crtvg.es/tvg/programas"));
        assert_eq!(stream_base("var url = 'https://cdnvod.crtvg.es/vod/_definst_/mp4:x.mp4/';").as_deref(), Some("https://cdnvod.crtvg.es/vod/_definst_/mp4:x.mp4"));
    }
}
