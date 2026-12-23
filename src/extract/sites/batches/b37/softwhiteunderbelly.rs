//! Soft White Underbelly (`www.softwhiteunderbelly.com/videos/<slug>`), a Vimeo OTT site: the video page names its
//! `embed.vhx.tv` player, handed to dx's VHX extractor with the site as Referer. Episodes are for subscribers: a
//! page that shows the "unauthorized" block answers LOGIN_REQUIRED (pass `--cookies` from a signed-in browser).

use super::common::{re, search};
use crate::extract::util::{html_unescape, smuggle_referer};
use crate::extract::{ExtractError, Extracted, Http, Result};
use std::sync::OnceLock;

const SITE: &str = "https://www.softwhiteunderbelly.com";

fn slug(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?softwhiteunderbelly\.com/videos/([\w-]+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    slug(url).is_some()
}

/// The VHX embed link of a watch page.
fn embed_url(html: &str) -> Option<String> {
    search(html, &[r#"embed_url:\s*["'](https?://embed\.vhx\.tv/videos/\d+[^"']*)"#]).map(|u| html_unescape(&u))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    slug(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(url, &[]).await?;
    if html.contains("<div id=\"watch-unauthorized\"") {
        if http.has_cookies_for(SITE) {
            return Err(ExtractError::login("Soft White Underbelly: this account is not subscribed to this content"));
        }
        return Err(ExtractError::login("Soft White Underbelly: this video is for subscribers; pass --cookies from a signed-in browser"));
    }
    let embed = embed_url(&html).ok_or_else(|| ExtractError::unavailable("Soft White Underbelly: no player on this page"))?;
    Ok(Extracted::Url { url: smuggle_referer(&embed, SITE) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_page() {
        assert_eq!(slug("https://www.softwhiteunderbelly.com/videos/kenneth-final1").as_deref(), Some("kenneth-final1"));
        assert!(!matches("https://www.softwhiteunderbelly.com/browse"));
        let html = r#"embed_url: "https://embed.vhx.tv/videos/3201266?api=1&amp;autoplay=1&amp;vimeo=1","#;
        assert_eq!(embed_url(html).as_deref(), Some("https://embed.vhx.tv/videos/3201266?api=1&autoplay=1&vimeo=1"));
    }
}
