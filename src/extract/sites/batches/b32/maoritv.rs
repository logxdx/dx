//! Māori Television (`maoritelevision.com/shows/<...>/<slug>`): the page's `data-main-video-id` is a Brightcove video,
//! handed to dx's Brightcove extractor on the channel's player (account 1614493167001). The site has moved to
//! maoriplus.co.nz, so old links now land on its home page (VIDEO_UNAVAILABLE).

use super::common::re;
use crate::extract::{ExtractError, Extracted, Http, Result};
use std::sync::OnceLock;

const BC: &str = "https://players.brightcove.net/1614493167001/HJlhIQhQf_default/index.html?videoId=";

fn slug(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?maoritelevision\.com/shows/(?:[^/]+/)+([^/?&#]+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    slug(url).is_some()
}

fn brightcove_id(html: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r#"data-main-video-id=["'](\d+)"#).captures(html).map(|c| c[1].to_string())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    slug(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (final_url, html) = http.get_text(url, &[]).await?;
    match brightcove_id(&html) {
        Some(id) => Ok(Extracted::Url { url: format!("{BC}{id}") }),
        None if !final_url.contains("maoritelevision.com/shows/") => {
            Err(ExtractError::unavailable("Māori Television: the site moved to maoriplus.co.nz and this show page is gone"))
        }
        None => Err(ExtractError::unavailable("Māori Television: no video on this page")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_page() {
        assert_eq!(slug("https://www.maoritelevision.com/shows/korero-mai/S01E054/korero-mai-series-1-episode-54").as_deref(), Some("korero-mai-series-1-episode-54"));
        assert!(!matches("https://www.maoritelevision.com/news"));
        assert_eq!(brightcove_id(r#"<div data-main-video-id="4774724855001">"#).as_deref(), Some("4774724855001"));
    }
}
