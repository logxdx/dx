//! Charlie Rose (`charlierose.com/videos/<id>`, `/episodes/<id>`, `/video/player/<id>`): the player page's `<video>`
//! tag lists the MP4 (and HLS when there is one; the CDN wants the player as Referer) and the English subtitles; its
//! Open Graph tags the title.

use super::common::{html5_media, page, re};
use crate::extract::util::meta;
use crate::extract::{ExtractError, Extracted, Http, Media, Result};
use std::sync::OnceLock;

fn video_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?charlierose\.com/(?:video|episode)(?:s|/player)/(\d+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let player = format!("https://charlierose.com/video/player/{id}");
    let (_, html) = page(http, &player, "Charlie Rose").await?;
    // The CDN refuses the files without the player page as Referer.
    let (mut formats, subtitles) = html5_media(&html, &player);
    for f in &mut formats {
        f.http_headers.insert("Referer".into(), player.clone());
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Charlie Rose: no video in the player"));
    }
    let title = meta(&html, &["og:title"]).map(|t| t.strip_suffix(" - Charlie Rose").map(str::to_string).unwrap_or(t));
    Ok(Extracted::Video(Media {
        title: title.unwrap_or_else(|| id.clone()),
        id,
        extractor: "CharlieRose".into(),
        webpage_url: url.to_string(),
        description: meta(&html, &["og:description"]),
        thumbnail: meta(&html, &["og:image"]),
        formats,
        subtitles,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(video_id("https://charlierose.com/videos/27996").as_deref(), Some("27996"));
        assert_eq!(video_id("https://charlierose.com/episodes/30887?autoplay=true").as_deref(), Some("30887"));
        assert_eq!(video_id("https://charlierose.com/video/player/27996").as_deref(), Some("27996"));
        assert!(!matches("https://charlierose.com/guests/123"));
    }
}
