//! Free Speech TV stories (`freespeech.org/stories/<slug>`): the page's video is a YouTube video, handed to dx's
//! YouTube extractor.

use super::common::{re, search};
use crate::extract::util::html_unescape;
use crate::extract::{ExtractError, Extracted, Http, Result};
use std::sync::OnceLock;

pub fn matches(url: &str) -> bool {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?freespeech\.org/stories/.+").is_match(url)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (final_url, page) = http.get_text(url, &[]).await?;
    if !final_url.contains("/stories/") {
        return Err(ExtractError::unavailable("Free Speech TV: this story is gone (the link leads to the home page)"));
    }
    let yt = search(&page, &[r#"data-video-url="([^"]+)""#, r#"<iframe[^>]+src="((?:https?:)?//(?:www\.)?youtube(?:-nocookie)?\.com/embed/[^"]+)""#])
        .map(|u| html_unescape(&u))
        .ok_or_else(|| ExtractError::unavailable("Free Speech TV: no video on this page"))?;
    let yt = if yt.starts_with("//") { format!("https:{yt}") } else { yt };
    Ok(Extracted::Url { url: yt })
}

#[cfg(test)]
mod tests {
    #[test]
    fn links() {
        assert!(super::matches("http://www.freespeech.org/stories/fcc-announces-net-neutrality-rollback-whats-stake/"));
        assert!(!super::matches("https://freespeech.org/"));
    }
}
