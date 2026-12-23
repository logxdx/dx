//! Nickelodeon (`nick.com/video-clips/<id>`, `/episodes/<id>`), through the MTV Networks code (a copy of batch 20's
//! `mtvservices`). Plays only in the US; provider-locked episodes answer LOGIN_REQUIRED.

use super::common::re;
use super::mtvservices;
use crate::extract::{ExtractError, Extracted, Http, Result};
use std::sync::OnceLock;

pub fn matches(url: &str) -> bool {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?nick\.com/(?:video-clips|episodes)/[\da-z]{6}").is_match(url)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if !matches(url) {
        return Err(ExtractError::unsupported(url));
    }
    mtvservices::extract(http, url, "nick.com", matches).await
}

#[cfg(test)]
mod tests {
    #[test]
    fn links() {
        assert!(super::matches("https://www.nick.com/episodes/u3smw8/wylde-pak-best-summer-ever-season-1-ep-1"));
        assert!(super::matches("https://www.nick.com/video-clips/0p4706/spongebob-squarepants-spongebob-loving-the-krusty-krab-for-7-minutes"));
        assert!(!super::matches("https://www.nick.com/shows/spongebob"));
        assert!(!super::matches("https://www.nick.com/video-clips/0p47"));
    }
}
