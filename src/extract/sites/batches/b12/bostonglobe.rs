//! The Boston Globe's article pages: the Brightcove players they embed (`<video data-brightcove-video-id ...>`),
//! handed to dx's Brightcove extractor. A page without one is left to the generic page scan (YouTube embeds and such).

use super::common::tag_attrs;
use crate::extract::util::meta;
use crate::extract::{Entry, Extracted, Http, Playlist, Result};
use regex::Regex;
use std::sync::OnceLock;

fn re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^https?://(?:www\.)?bostonglobe\.com/.*/(?P<id>[^/]+)/\w+(?:\.html)?").unwrap())
}

pub fn matches(url: &str) -> bool {
    re().is_match(url)
}

/// (video id, Brightcove player link) of each of a page's `<video>` tags.
fn players(page: &str) -> Vec<(String, String)> {
    static VIDEO: OnceLock<Regex> = OnceLock::new();
    let v = VIDEO.get_or_init(|| Regex::new(r"(?i)<video[^>]+>").unwrap());
    let mut out: Vec<(String, String)> = Vec::new();
    for m in v.find_iter(page) {
        let a = tag_attrs(m.as_str());
        let (Some(id), Some(acc), Some(player), Some(embed)) =
            (a.get("data-brightcove-video-id"), a.get("data-account"), a.get("data-player"), a.get("data-embed"))
        else {
            continue;
        };
        if [id, acc, player, embed].iter().any(|s| s.is_empty()) {
            continue;
        }
        let u = format!("https://players.brightcove.net/{acc}/{player}_{embed}/index.html?videoId={id}");
        if !out.iter().any(|(_, x)| *x == u) {
            out.push((id.clone(), u));
        }
    }
    out
}

/// None when the page embeds no Brightcove player (the page scan takes it then).
pub async fn extract(http: &Http, url: &str) -> Option<Result<Extracted>> {
    let page_id = re().captures(url)?["id"].to_string();
    let page = match http.get_text(url, &[]).await {
        Ok((_, p)) => p,
        Err(e) => return Some(Err(e)),
    };
    let found = players(&page);
    match found.len() {
        0 => None,
        1 => Some(Ok(Extracted::Url { url: found[0].1.clone() })),
        _ => Some(Ok(Extracted::Playlist(Playlist {
            id: page_id.clone(),
            title: meta(&page, &["og:title"]).unwrap_or(page_id),
            extractor: "BostonGlobe".into(),
            webpage_url: url.into(),
            entries: found.into_iter().map(|(id, u)| Entry { url: u, id: Some(id), ..Default::default() }).collect(),
            ..Default::default()
        }))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_players() {
        assert!(matches("http://www.bostonglobe.com/metro/2017/02/11/tree-finally-succumbs-disease-leaving-hole-neighborhood/h1b4lviqzMTIn9sVy8F3gP/story.html"));
        assert!(matches("https://www.bostonglobe.com/2024/05/01/metro/some-story/"));
        assert!(!matches("https://www.bostonglobe.com/"));
        let page = r#"<video data-brightcove-video-id="5320421710001" data-account="245991542" data-player="SJWAiyYWg" data-embed="default" class="video-js" controls itemscope>"#;
        assert_eq!(
            players(page),
            vec![("5320421710001".to_string(), "https://players.brightcove.net/245991542/SJWAiyYWg_default/index.html?videoId=5320421710001".to_string())]
        );
        assert!(players(r#"<video src="a.mp4">"#).is_empty());
    }
}
