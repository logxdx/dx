//! BET (`bet.com/video-clips/<id>`, `/episodes/<id>`), through the MTV Networks code (a copy of batch 23's
//! `mtvservices`). Plays only in the US; provider-locked episodes answer LOGIN_REQUIRED.

use super::common::re;
use super::mtvservices;
use crate::extract::{ExtractError, Extracted, Http, Result};
use std::sync::OnceLock;

pub fn matches(url: &str) -> bool {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?bet\.com/(?:video-clips|episodes)/[\da-z]{6}").is_match(url)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if !matches(url) {
        return Err(ExtractError::unsupported(url));
    }
    mtvservices::extract(http, url, "bet.com", matches).await
}

#[cfg(test)]
mod tests {
    #[test]
    fn links() {
        assert!(super::matches("https://www.bet.com/video-clips/w9mk7v"));
        assert!(super::matches("https://www.bet.com/episodes/nmce72/tyler-perry-s-sistas-heavy-is-the-crown-season-9-ep-5"));
        assert!(!super::matches("https://www.bet.com/shows/sistas"));
        assert!(!super::matches("https://www.bet.com/video-clips/w9m"));
    }
}
