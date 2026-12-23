//! Mediaite articles (`mediaite.com/<section>/<slug>/`): the page embeds a JW Player video, played from JW's public
//! media feed.

use super::common::{jw_media, page, re};
use crate::extract::util::{host, path_parts};
use crate::extract::{ExtractError, Extracted, Http, Result};
use std::sync::OnceLock;

pub fn matches(url: &str) -> bool {
    let h = host(url);
    if !(h == "mediaite.com" || h == "www.mediaite.com") || !url.starts_with("http") {
        return false;
    }
    let p = path_parts(url);
    p.len() >= 2 && p[0] != "category" && p[..2].iter().all(|s| !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '-'))
}

fn jw_id(html: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    static RE2: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r#""https://cdn\.jwplayer\.com/players/(\w+)"#)
        .captures(html)
        .or_else(|| re(&RE2, r#"data-video-id\s*=\s*"([^"]+)""#).captures(html))
        .map(|c| c[1].to_string())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if !matches(url) {
        return Err(ExtractError::unsupported(url));
    }
    let (_, html) = page(http, url, "Mediaite").await?;
    let id = jw_id(&html).ok_or_else(|| ExtractError::unavailable("Mediaite: no video on this page"))?;
    let mut m = jw_media(http, &id, "Mediaite", url).await?;
    m.webpage_url = url.into();
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert!(matches("https://www.mediaite.com/sports/bill-burr-roasts-nfl-for-promoting-black-lives-matter-while-scheduling-more-games-after-all-the-sht-they-know-about-cte/"));
        assert!(matches("https://www.mediaite.com/tv/joe-scarborough-goes-off/"));
        assert!(!matches("https://www.mediaite.com/category/tv/"));
        assert!(!matches("https://www.mediaite.com/tv/"));
        assert!(!matches("https://www.example.com/tv/joe/"));
        assert_eq!(jw_id(r#"<script src="https://cdn.jwplayer.com/players/eeFcK4Xm-abc.js">"#).as_deref(), Some("eeFcK4Xm"));
        assert_eq!(jw_id(r#"<div data-video-id="sEIWvKR7">"#).as_deref(), Some("sEIWvKR7"));
    }
}
