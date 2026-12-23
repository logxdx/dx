//! Comedy Central (`cc.com/video-clips/<id>`), through the shared MTV Networks code. Plays only in the US.

use super::common::re;
use super::mtvservices;
use crate::extract::{ExtractError, Extracted, Http, Result};
use std::sync::OnceLock;

pub fn matches(url: &str) -> bool {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?cc\.com/video-clips/[\da-z]{6}").is_match(url)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if !matches(url) {
        return Err(ExtractError::unsupported(url));
    }
    mtvservices::extract(http, url, "ComedyCentral", matches).await
}

#[cfg(test)]
mod tests {
    #[test]
    fn links() {
        assert!(super::matches("https://www.cc.com/video-clips/wl12cx"));
        assert!(super::matches("https://www.cc.com/video-clips/wl12cx/the-daily-show-alison-brie"));
        assert!(!super::matches("https://southpark.cc.com/video-clips/d7wr06/south-park"));
        assert!(!super::matches("https://www.cc.com/episodes/abcdef"));
    }
}
