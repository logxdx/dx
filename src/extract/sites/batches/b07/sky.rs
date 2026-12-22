//! Sky News and Sky Sports: video pages (`news.sky.com/video/<slug>-<n>`, `skysports.com/watch/video/.../<n>/<slug>`)
//! and stories (`news.sky.com/story/<slug>-<n>`, `skysports.com/<sport>/news/<n>/<n>/<slug>`). Each `sdc-site-video`
//! block names a Brightcove video, handed to dx's Brightcove extractor; a story lists its videos
//! (`<story>#dx-item=<video id>` opens one). Sky News answers non-UK visitors with Akamai's "Access Denied".

use super::common::{attrs, brightcove_url, item_link, page, split_item};
use crate::extract::util::{meta, path_parts, smuggle_referer};
use crate::extract::{Entry, ExtractError, Extracted, Http, Playlist, Result};
use regex::Regex;
use std::collections::BTreeMap;
use std::sync::OnceLock;

#[derive(Debug, PartialEq, Clone, Copy)]
enum Kind {
    NewsVideo,
    NewsStory,
    SportsVideo,
    SportsNews,
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn kind(url: &str) -> Option<(Kind, String)> {
    let h = url::Url::parse(url).ok()?.host_str()?.to_ascii_lowercase();
    let p = path_parts(url);
    let ps: Vec<&str> = p.iter().map(String::as_str).collect();
    static NEWS: OnceLock<Regex> = OnceLock::new();
    let news = NEWS.get_or_init(|| Regex::new(r"^[0-9a-z-]+-([0-9]+)$").unwrap());
    let all_digits = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
    match h.as_str() {
        "news.sky.com" => match ps.as_slice() {
            ["video", slug] => news.captures(slug).map(|c| (Kind::NewsVideo, c[1].to_string())),
            ["story", slug] => news.captures(slug).map(|c| (Kind::NewsStory, c[1].to_string())),
            _ => None,
        },
        "skysports.com" | "www.skysports.com" => {
            if ps.len() >= 3 && ps[0] == "watch" && ps[1] == "video" {
                return ps[2..].iter().find(|s| all_digits(s)).map(|id| (Kind::SportsVideo, id.to_string()));
            }
            let i = ps.iter().position(|s| *s == "news")?;
            match ps.get(i + 1..)? {
                [a, b, ..] if all_digits(a) && all_digits(b) => Some((Kind::SportsNews, b.to_string())),
                // The current form, which the old one redirects to: `news/<article>/<slug>`.
                [a, slug] if all_digits(a) && !all_digits(slug) => Some((Kind::SportsNews, a.to_string())),
                _ => None,
            }
        }
        _ => None,
    }
}

/// The page's video blocks (`<div ... data-component-name="sdc-site-video">`), in order.
fn blocks(html: &str) -> Vec<BTreeMap<String, String>> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"(?s)<div[^>]+data-(?:component-name|fn)="sdc-(?:articl|sit)e-video"[^>]*>"#).unwrap());
    let mut seen = std::collections::HashSet::new();
    re.find_iter(html)
        .map(|m| attrs(m.as_str()))
        .filter(|a| a.get("data-provider").is_some_and(|p| p == "brightcove") && a.get("data-video-id").is_some_and(|v| seen.insert(v.clone())))
        .collect()
}

fn link(b: &BTreeMap<String, String>, page_url: &str) -> String {
    let account = b.get("data-account-id").filter(|a| !a.is_empty()).map(String::as_str).unwrap_or("6058004172001");
    let player = b.get("data-player-id").filter(|p| !p.is_empty()).map(String::as_str).unwrap_or("RC9PQUaJ6");
    smuggle_referer(&brightcove_url(account, player, &b["data-video-id"]), page_url)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (base, item) = split_item(url);
    let (k, id) = kind(&base).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page_url, html) = page(http, &base, "Sky", &[]).await?;
    let found = blocks(&html);
    if let Some(item) = item {
        let b = found.iter().find(|b| b["data-video-id"] == item).ok_or_else(|| ExtractError::unavailable("Sky: that video is no longer on the page"))?;
        return Ok(Extracted::Url { url: link(b, &page_url) });
    }
    match k {
        Kind::NewsVideo | Kind::SportsVideo => {
            let b = found.first().ok_or_else(|| ExtractError::unavailable("Sky: no video on this page"))?;
            Ok(Extracted::Url { url: link(b, &page_url) })
        }
        Kind::NewsStory | Kind::SportsNews => {
            let entries = found
                .iter()
                .map(|b| Entry { url: item_link(&base, &b["data-video-id"]), id: Some(b["data-video-id"].clone()), ..Default::default() })
                .collect();
            Ok(Extracted::Playlist(Playlist {
                id,
                title: meta(&html, &["og:title"]).unwrap_or_default(),
                extractor: if k == Kind::NewsStory { "sky:news:story" } else { "sky:sports:news" }.into(),
                webpage_url: page_url,
                entries,
                ..Default::default()
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(kind("http://www.skysports.com/watch/video/10328419/bale-its-our-time-to-shine"), Some((Kind::SportsVideo, "10328419".into())));
        assert_eq!(kind("https://www.skysports.com/watch/video/sports/f1/12160544/abu-dhabi-gp-the-notebook").unwrap().1, "12160544");
        assert!(kind("https://www.skysports.com/watch/video/tv-shows/12118508/rainford-brent-how-ace-programme-helps").is_some());
        assert_eq!(kind("https://news.sky.com/video/russian-plane-inspected-after-deadly-fire-11712962"), Some((Kind::NewsVideo, "11712962".into())));
        assert_eq!(
            kind("https://news.sky.com/story/budget-2021-chancellor-rishi-sunak-vows-address-will-deliver-strong-economy-fit-for-a-new-age-of-optimism-12445425"),
            Some((Kind::NewsStory, "12445425".into()))
        );
        assert_eq!(
            kind("http://www.skysports.com/golf/news/12176/10871916/dustin-johnson-ready-to-conquer-players-championship-at-tpc-sawgrass"),
            Some((Kind::SportsNews, "10871916".into()))
        );
        assert_eq!(
            kind("https://www.skysports.com/golf/news/10871916/dustin-johnson-ready-to-conquer-players-championship-at-tpc-sawgrass"),
            Some((Kind::SportsNews, "10871916".into()))
        );
        assert!(kind("https://news.sky.com/uk").is_none());
        assert!(kind("https://www.skysports.com/football/news").is_none());
    }

    #[test]
    fn video_blocks() {
        let html = r#"<div class="sdc-site-video" data-account-id="6057984924001" data-component-name="sdc-site-video" data-provider="brightcove" data-player-id="DESF5xFjJ" data-video-id="ref:Uxa3d1aj"></div>
            <div data-fn="sdc-site-video" data-provider="brightcove" data-video-id="ref:Uxa3d1aj"></div>
            <div data-component-name="sdc-article-video" data-provider="brightcove" data-video-id="123"></div>"#;
        let b = blocks(html);
        assert_eq!(b.len(), 2);
        assert!(link(&b[0], "https://x/").starts_with("https://players.brightcove.net/6057984924001/DESF5xFjJ_default/index.html?videoId=ref%3AUxa3d1aj"));
        assert!(link(&b[1], "https://x/").starts_with("https://players.brightcove.net/6058004172001/RC9PQUaJ6_default/index.html?videoId=123"));
    }
}
