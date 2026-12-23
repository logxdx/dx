//! Breitbart videos (`breitbart.com/videos/v/<id>`): JW Player media, read from JW's public feed (dx's JW Player
//! reader), titled after the page.

use crate::extract::sites::jwplayer;
use super::common::unescape_text;
use crate::extract::util::{html_title, meta};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use regex::Regex;
use std::sync::OnceLock;

fn re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^https?://(?:www\.)?breitbart\.com/videos/v/(?P<id>[^/?#]+)").unwrap())
}

pub fn matches(url: &str) -> bool {
    re().is_match(url)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = re().captures(url).map(|c| c["id"].to_string()).ok_or_else(|| ExtractError::unsupported(url))?;
    let page = http.get_text(url, &[]).await.map(|(_, p)| p).unwrap_or_default();
    let title = meta(&page, &["og:title", "twitter:title"]).or_else(|| html_title(&page)).map(|t| unescape_text(&t));
    let mut m = match http.get_json(&format!("https://cdn.jwplayer.com/v2/media/{id}"), &[]).await {
        Ok(feed) => jwplayer::media_from_item(&feed["playlist"][0], "BreitBart", url)?,
        // The HLS manifest yt-dlp reads, when the feed is closed.
        Err(_) => Media {
            id: id.clone(),
            title: id.clone(),
            webpage_url: url.into(),
            formats: vec![Format::hls("hls", &format!("https://cdn.jwplayer.com/manifests/{id}.m3u8"))],
            ..Default::default()
        },
    };
    m.id = id;
    m.extractor = "BreitBart".into();
    if let Some(t) = title {
        m.title = t;
    }
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    #[test]
    fn urls() {
        assert!(super::matches("https://www.breitbart.com/videos/v/5cOz1yup/?pl=Ij6NDOji"));
        assert!(super::matches("https://www.breitbart.com/videos/v/eaiZjVOn/"));
        assert!(!super::matches("https://www.breitbart.com/politics/2020/06/19/x/"));
    }
}
