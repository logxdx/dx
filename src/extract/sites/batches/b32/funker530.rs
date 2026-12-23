//! Funker530 (`funker530.com/video/<slug>`): the page embeds a Rumble or YouTube player, handed to dx's extractor for
//! it. The site has since become a script-built app whose page carries no player (videos now load from its API onto
//! Bunny Stream): such a page answers EXTRACTOR_FAILED with the reason.

use super::common::re;
use crate::extract::{ExtractError, Extracted, Http, Result};
use std::sync::OnceLock;

fn slug(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?funker530\.com/video/([^/?#]+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    slug(url).is_some()
}

/// The page's Rumble embed, else its YouTube embed.
fn embed(html: &str) -> Option<String> {
    static RUMBLE: OnceLock<regex::Regex> = OnceLock::new();
    static YT: OnceLock<regex::Regex> = OnceLock::new();
    if let Some(c) = re(&RUMBLE, r#"(?:<(?:script|iframe)[^>]+\bsrc=|["']embedUrl["']\s*:\s*)["'](https?://(?:www\.)?rumble\.com/embed/[0-9a-z.]+/?)"#).captures(html) {
        return Some(c[1].to_string());
    }
    re(&YT, r#"<iframe[^>]+src=["'](?:https?:)?//(?:www\.)?youtube(?:-nocookie)?\.com/embed/([\w-]{11})"#)
        .captures(html)
        .map(|c| format!("https://www.youtube.com/watch?v={}", &c[1]))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    slug(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(url, &[]).await?;
    if let Some(u) = embed(&html) {
        return Ok(Extracted::Url { url: u });
    }
    if html.contains(r#"<div id="root"></div>"#) {
        return Err(ExtractError::new("EXTRACTOR_FAILED", "Funker530: the site became a script-built app whose pages carry no player; dx doesn't read its new API yet"));
    }
    Err(ExtractError::unavailable("Funker530: no videos found on this page"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_embeds() {
        assert_eq!(slug("https://funker530.com/video/azov-patrol-caught-in-open-under-automatic-grenade-launcher-fire/").as_deref(), Some("azov-patrol-caught-in-open-under-automatic-grenade-launcher-fire"));
        assert!(!matches("https://funker530.com/"));
        assert_eq!(embed(r#"<iframe src="https://rumble.com/embed/v2qbmu4/?pub=4"></iframe>"#).as_deref(), Some("https://rumble.com/embed/v2qbmu4/"));
        assert_eq!(embed(r#"<iframe width="1" src="https://www.youtube.com/embed/k-pk4bOvoac?rel=0">"#).as_deref(), Some("https://www.youtube.com/watch?v=k-pk4bOvoac"));
        assert!(embed("<p>none</p>").is_none());
    }
}
