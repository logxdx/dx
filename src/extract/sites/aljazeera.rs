//! Al Jazeera (`aljazeera.com`, `aljazeera.net` and its language sites): video, programme and news pages, whose
//! player is a Brightcove video (handed to the Brightcove extractor). Pages that embed YouTube instead go to the
//! generic extractor, which hands that on.

use crate::extract::util::{host, html_unescape, path_parts, smuggle_referer};
use crate::extract::{ExtractError, Extracted, Http, Result};
use regex::Regex;
use std::sync::OnceLock;

pub fn matches(url: &str) -> bool {
    let h = host(url);
    if !(h == "aljazeera.com" || h == "aljazeera.net" || h.ends_with(".aljazeera.com") || h.ends_with(".aljazeera.net")) {
        return false;
    }
    // `/<kind>[/<show>]/YYYY/M/D/<slug>`.
    let p = path_parts(url);
    let year = p.iter().position(|s| s.len() == 4 && s.chars().all(|c| c.is_ascii_digit()));
    matches!(p.first().map(String::as_str), Some("video" | "videos" | "program" | "programs" | "features" | "news" | "economy" | "sports"))
        && year.is_some_and(|y| y + 3 < p.len())
}

/// The page's Brightcove player link.
fn brightcove(html: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r#"https?:(?:\\?/){2}players\.brightcove\.net(?:\\?/)(\d+)(?:\\?/)([A-Za-z0-9-]+)_([A-Za-z0-9-]+)(?:\\?/)index\.html\?videoId=(\d+)"#).unwrap()
    });
    let c = re.captures(html)?;
    Some(format!("https://players.brightcove.net/{}/{}_{}/index.html?videoId={}", &c[1], &c[2], &c[3], &c[4]))
}

/// Brightcove player data in attributes (`data-video-id` with the account and player).
fn brightcove_attrs(html: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"(?is)<[^>]+data-video-id="(\d{6,})"[^>]*>"#).unwrap());
    static ATTR: OnceLock<Regex> = OnceLock::new();
    let attr = ATTR.get_or_init(|| Regex::new(r#"data-(account|player|embed)(?:-id)?="([^"]+)""#).unwrap());
    let c = re.captures(html)?;
    let tag = c.get(0)?.as_str();
    let get = |k: &str| attr.captures_iter(tag).find(|a| &a[1] == k).map(|a| html_unescape(&a[2]));
    let account = get("account")?;
    let player = get("player").unwrap_or_else(|| "default".into());
    let embed = get("embed").unwrap_or_else(|| "default".into());
    Some(format!("https://players.brightcove.net/{account}/{player}_{embed}/index.html?videoId={}", &c[1]))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (page_url, html) = http.get_text(url, &[]).await?;
    match brightcove(&html).or_else(|| brightcove_attrs(&html)) {
        Some(bc) => Ok(Extracted::Url { url: smuggle_referer(&bc, &page_url) }),
        None => super::generic::extract(http, &page_url).await.map_err(|e| {
            if e.code == "UNSUPPORTED_URL" {
                ExtractError::unavailable("Al Jazeera: no video on this page")
            } else {
                e
            }
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_players() {
        assert!(matches("https://www.aljazeera.com/video/newsfeed/2026/12/22/six-storey-building-collapses-in-konya-turkiye"));
        assert!(matches("https://balkans.aljazeera.net/videos/2021/11/6/djokovic-usao-u-finale-mastersa-u-parizu"));
        assert!(matches("https://www.aljazeera.com/program/the-bottom-line/2026/12/20/x"));
        assert!(!matches("https://www.aljazeera.com/video/"));
        let html = r#"{"embedUrl":"https:\/\/players.brightcove.net\/665003303001\/6tKQRAx7lu_default\/index.html?videoId=6410015984112"}"#;
        assert_eq!(
            brightcove(html).as_deref(),
            Some("https://players.brightcove.net/665003303001/6tKQRAx7lu_default/index.html?videoId=6410015984112")
        );
        let html = r#"<video-js data-video-id="6280641530001" data-account="911432371001" data-player="csvTfAlKW">"#;
        assert_eq!(
            brightcove_attrs(html).as_deref(),
            Some("https://players.brightcove.net/911432371001/csvTfAlKW_default/index.html?videoId=6280641530001")
        );
    }
}
