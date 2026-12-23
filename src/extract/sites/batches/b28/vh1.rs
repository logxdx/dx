//! VH1 (`vh1.com/video-clips/<id>`, `/episodes/<id>`), through the MTV Networks code (a copy of batch 23's
//! `mtvservices`). Plays only in the US; provider-locked episodes answer LOGIN_REQUIRED.

use super::common::re;
use super::mtvservices;
use crate::extract::{ExtractError, Extracted, Http, Result};
use std::sync::OnceLock;

pub fn matches(url: &str) -> bool {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?vh1\.com/(?:video-clips|episodes)/[\da-z]{6}").is_match(url)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if !matches(url) {
        return Err(ExtractError::unsupported(url));
    }
    mtvservices::extract(http, url, "vh1.com", matches).await
}

#[cfg(test)]
mod tests {
    #[test]
    fn links() {
        assert!(super::matches("https://www.vh1.com/episodes/d06ta1/barely-famous-barely-famous-season-1-ep-1"));
        assert!(super::matches("https://www.vh1.com/video-clips/ryzt2n/love-hip-hop-miami-love-hip-hop-miami-season-5-recap"));
        assert!(!super::matches("https://www.vh1.com/shows/love-hip-hop"));
    }
}
