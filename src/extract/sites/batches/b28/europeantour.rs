//! DP World Tour (europeantour.com) videos (`/dpworld-tour/[news/]video/<slug>`): Brightcove videos of the tour's
//! account, played by dx's Brightcove extractor. The page names the player link (or, as yt-dlp reads it, the player's
//! `video-id` and the `ACCOUNT_ID`).

use super::common::{brightcove_link, brightcove_media, page, re};
use crate::extract::{ExtractError, Extracted, Http, Result};
use std::sync::OnceLock;

const ACCOUNT: &str = "5136026580001";

pub fn matches(url: &str) -> bool {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?europeantour\.com/dpworld-tour/(?:news/)?video/[^/&?#$]+").is_match(url)
}

/// The Brightcove player link the page plays.
fn player_link(html: &str) -> Option<String> {
    static LINK: OnceLock<regex::Regex> = OnceLock::new();
    static ATTR: OnceLock<regex::Regex> = OnceLock::new();
    static ACC: OnceLock<regex::Regex> = OnceLock::new();
    if let Some(c) = re(&LINK, r"players\.brightcove\.net/(\d+)/([\w-]+)_default/index\.html\?videoId=(\d+)").captures(html) {
        return Some(brightcove_link(&c[1], &c[2], &c[3]));
    }
    let vid = re(&ATTR, r#"brightcove-player\s?video-id="(\d+)""#).captures(html)?[1].to_string();
    let acc = re(&ACC, r#""ACCOUNT_ID":"(\d+)""#).captures(html).map(|c| c[1].to_string()).unwrap_or_else(|| ACCOUNT.into());
    Some(brightcove_link(&acc, "default", &vid))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if !matches(url) {
        return Err(ExtractError::unsupported(url));
    }
    let (page_url, html) = page(http, url, "European Tour").await?;
    let link = player_link(&html).ok_or_else(|| ExtractError::unavailable("European Tour: no video on this page"))?;
    let mut m = brightcove_media(http, &link).await?;
    m.webpage_url = page_url;
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert!(matches("https://www.europeantour.com/dpworld-tour/news/video/the-best-shots-of-the-2021-seasons/"));
        assert!(matches("https://www.europeantour.com/dpworld-tour/video/the-best-shots-of-the-2021-seasons"));
        assert!(!matches("https://www.europeantour.com/dpworld-tour/news/articles/x"));
        assert_eq!(
            player_link(r#"src="https://players.brightcove.net/5136026580001/default_default/index.html?videoId=6287788195001""#).as_deref(),
            Some("https://players.brightcove.net/5136026580001/default_default/index.html?videoId=6287788195001")
        );
        assert_eq!(
            player_link(r#"<div class="brightcove-player video-id="62">..."ACCOUNT_ID":"77""#).as_deref(),
            Some("https://players.brightcove.net/77/default_default/index.html?videoId=62")
        );
    }
}
