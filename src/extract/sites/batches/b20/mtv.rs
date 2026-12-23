//! MTV (`mtv.com/video-clips/<id>`, `/episodes/<id>`), through the shared MTV Networks code. Plays only in the US.

use super::common::re;
use super::mtvservices;
use crate::extract::{ExtractError, Extracted, Http, Result};
use std::sync::OnceLock;

pub fn matches(url: &str) -> bool {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?mtv\.com/(?:video-clips|episodes)/[\da-z]{6}").is_match(url)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if !matches(url) {
        return Err(ExtractError::unsupported(url));
    }
    mtvservices::extract(http, url, "MTV", matches).await
}

#[cfg(test)]
mod tests {
    #[test]
    fn links() {
        assert!(super::matches("https://www.mtv.com/video-clips/syolsj"));
        assert!(super::matches("https://www.mtv.com/episodes/uzvigh"));
        assert!(super::matches("https://mtv.com/episodes/uzvigh/ridiculousness-ct"));
        assert!(!super::matches("https://www.mtv.com/shows/ridiculousness"));
        assert!(!super::matches("https://www.mtv.com/video-clips/syo"));
    }
}
