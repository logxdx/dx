//! OnePlace (`oneplace.com/ministries/<ministry>/listen/<slug>-<id>.html`): a Christian radio programme's episode,
//! one MP3 named in the page's player.

use super::common::{clean_html, re, search};
use crate::extract::util::{html_unescape, meta};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use std::sync::OnceLock;

fn episode_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://www\.oneplace\.com/\w+/[^/]+/listen/[\w-]+-(\d+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    episode_id(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = episode_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http.get_text(url, &[]).await?;
    let audio = search(&page, &[r#"mp3-url\s*=\s*"(https?://[^"]+)"#, r#"<div[^>]+id\s*=\s*"player"[^>]+data-media-url\s*=\s*"([^"]+)"#])
        .map(|u| html_unescape(&u))
        .ok_or_else(|| ExtractError::unavailable("OnePlace: no audio on this page"))?;
    let title = search(&page, &[r#"<div[^>]class\s*=\s*"details"[^>]+>[^<]<h2[^>]+>([^>]+)>"#])
        .map(|t| clean_html(t.trim_end_matches("</h2")))
        .or_else(|| meta(&page, &["og:title", "title"]))
        .unwrap_or_else(|| id.clone());
    let description = search(&page, &[r#"(?s)<div[^>]+class="[^"]+epDesc"[^>]*>\s*(.+?)\s*</div>"#]).map(|d| clean_html(&d)).filter(|d| !d.is_empty());
    Ok(Extracted::Video(Media {
        id,
        title,
        extractor: "OnePlacePodcast".into(),
        webpage_url: url.into(),
        description,
        formats: vec![Format::http("mp3", &audio, "mp3").audio_only("mp3")],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(
            episode_id("https://www.oneplace.com/ministries/a-daily-walk/listen/living-in-the-last-days-part-2-958461.html").as_deref(),
            Some("958461")
        );
        assert!(!matches("https://www.oneplace.com/ministries/a-daily-walk/"));
    }
}
