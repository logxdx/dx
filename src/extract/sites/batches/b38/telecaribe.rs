//! Telecaribe Play (yt-dlp's TelecaribePlay, `play.telecaribe.co/<page>`), a Wix site: the page's first page id
//! leads to its `features_<id>` JSON, whose components point at an embedded player page. That page either sets the
//! live HLS source (`/live`, `/liveplus`, the latter for Colombia only) or lists a programme's episodes as MP4 links.

use super::common::{json, page, re};
use crate::extract::util::{html_unescape, jstr, meta};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;
use std::sync::OnceLock;

const SITE: &str = "Telecaribe Play";

fn display_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    Some(re(&RE, r"^https?://(?:www\.)?play\.telecaribe\.co/([\w-]+)").captures(url)?[1].to_string())
}

pub fn matches(url: &str) -> bool {
    display_id(url).is_some()
}

/// The link of the page's `features_<page id>` JSON.
fn features_url(html: &str) -> Option<String> {
    static ID1: OnceLock<regex::Regex> = OnceLock::new();
    static ID2: OnceLock<regex::Regex> = OnceLock::new();
    let id = re(&ID1, r#"window\.firstPageId\s*=\s*["']([^"']+)"#)
        .captures(html)
        .or_else(|| re(&ID2, r#"<div[^>]+id\s*=\s*"pageBackground_([^"]+)"#).captures(html))?[1]
        .to_string();
    let link = regex::Regex::new(&format!(r#"<link[^>]+href\s*=\s*"([^"]+)"[^>]+id\s*=\s*"features_{}""#, regex::escape(&id))).ok()?;
    Some(html_unescape(&link.captures(html)?[1]))
}

/// The last component `url` of the features' render props: the player page.
fn player_url(features: &Value) -> Option<String> {
    let props = features["props"]["render"]["compProps"].as_object()?;
    props.values().filter_map(|p| jstr(p, &["url"])).filter(|u| u.starts_with("http")).last()
}

fn clean_title(t: Option<String>) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    t.map(|t| re(&RE, r"\s*\|\s*Telecaribe\s*VOD").replace_all(&t, "").trim().to_string()).filter(|t| !t.is_empty())
}

fn live_source(player: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    Some(re(&RE, r#"(?:let|const|var)\s+source\s*=\s*["']([^"']+)"#).captures(player)?[1].to_string())
}

fn mp4_links(player: &str) -> Vec<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r#"<a[^>]+href\s*=\s*"([^"]+\.mp4)"#).captures_iter(player).map(|c| html_unescape(&c[1])).collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = display_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = page(http, url, SITE).await?;
    let features = features_url(&html).ok_or_else(|| ExtractError::parse(format!("{SITE}: no page features on the page")))?;
    let features = json(http, &features, SITE, &[]).await?;
    let player_link = player_url(&features).ok_or_else(|| ExtractError::unavailable(format!("{SITE}: no player on this page")))?;
    let (_, player) = page(http, &player_link, SITE).await?;
    let title = clean_title(meta(&html, &["og:title"]));
    match live_source(&player) {
        Some(src) => Ok(Extracted::Video(Media {
            title: title.unwrap_or_else(|| id.clone()),
            id,
            extractor: "TelecaribePlay".into(),
            webpage_url: url.to_string(),
            is_live: Some(true),
            formats: vec![Format::hls("hls", &src)],
            ..Default::default()
        })),
        None => {
            let entries: Vec<Entry> = mp4_links(&player).into_iter().map(|u| Entry { url: u, ..Default::default() }).collect();
            if entries.is_empty() {
                return Err(ExtractError::unavailable(format!("{SITE}: no videos on this page")));
            }
            Ok(Extracted::Playlist(Playlist {
                title: title.unwrap_or_else(|| id.clone()),
                id,
                extractor: "TelecaribePlay".into(),
                webpage_url: url.to_string(),
                uploader: None,
                entries,
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_pages() {
        assert_eq!(display_id("https://www.play.telecaribe.co/breicok").as_deref(), Some("breicok"));
        assert_eq!(display_id("https://www.play.telecaribe.co/si-fue-gol-de-yepes").as_deref(), Some("si-fue-gol-de-yepes"));
        assert!(!matches("https://www.telecaribe.co/breicok"));
        let html = r#"<script>window.firstPageId = 'abc12';</script><link rel="preload" href="https://siteassets.parastorage.com/pages/features?x=1&amp;y=2" id="features_abc12">"#;
        assert_eq!(features_url(html).as_deref(), Some("https://siteassets.parastorage.com/pages/features?x=1&y=2"));
        let f = serde_json::json!({"props":{"render":{"compProps":{"a":{"x":1},"b":{"url":"https://www-play-telecaribe-co.filesusr.com/html/p.html"}}}}});
        assert_eq!(player_url(&f).as_deref(), Some("https://www-play-telecaribe-co.filesusr.com/html/p.html"));
        assert_eq!(clean_title(Some("Breicok | Telecaribe VOD".into())).as_deref(), Some("Breicok"));
        assert_eq!(live_source("const source = 'https://x/live.m3u8';").as_deref(), Some("https://x/live.m3u8"));
        assert_eq!(mp4_links(r#"<a class="x" href="https://v/1.mp4">1</a><a href="https://v/2.mp4">"#), ["https://v/1.mp4", "https://v/2.mp4"]);
    }
}
