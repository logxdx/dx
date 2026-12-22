//! BFMTV and RMC (`bfmtv.com/<section>/<slug>_VN-<12 digits>.html` videos, `..._AV-/_AN-/_AD-...` articles, and the
//! `bfmtv.com/(<channel>/)en-direct/` live streams). Each player block names a Brightcove video; the current pages also
//! carry the player's signed HLS link (`data-video-url`), used as is, with Brightcove's own player as the fallback.
//! An article lists its videos (`<article>#dx-item=<video id>` opens one).

use super::common::{attrs, brightcove_url, item_link, page, split_item};
use crate::extract::util::{html_unescape, meta, smuggle_referer};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use regex::Regex;
use std::collections::BTreeMap;
use std::sync::OnceLock;

#[derive(Debug, PartialEq, Clone, Copy)]
enum Kind {
    Video,
    Article,
    Live,
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn kind(url: &str) -> Option<(Kind, String)> {
    let h = url::Url::parse(url).ok()?.host_str()?.to_ascii_lowercase();
    if !matches!(h.as_str(), "bfmtv.com" | "www.bfmtv.com" | "rmc.bfmtv.com") {
        return None;
    }
    let path = url::Url::parse(url).ok()?.path().to_string();
    static PAGE: OnceLock<Regex> = OnceLock::new();
    static LIVE: OnceLock<Regex> = OnceLock::new();
    let page = PAGE.get_or_init(|| Regex::new(r"^/(?:[^/]+/)*[^/?&#]+_([VA])[A-Z]-(\d{12})\.html$").unwrap());
    if let Some(c) = page.captures(&path) {
        let k = if &c[1] == "V" { Kind::Video } else { Kind::Article };
        return Some((k, c[2].to_string()));
    }
    let live = LIVE.get_or_init(|| Regex::new(r"^/((?:[^/]+/)?en-direct)/?$").unwrap());
    live.captures(&path).map(|c| (Kind::Live, c[1].to_string()))
}

/// The player blocks of a page (`<div ... data-video-id=...>`), in order.
fn blocks(html: &str) -> Vec<BTreeMap<String, String>> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"(?s)<div[^>]+\bdata-video-id=[^>]+>"#).unwrap());
    let mut seen = std::collections::HashSet::new();
    re.find_iter(html)
        .map(|m| attrs(m.as_str()))
        .filter(|a| a.get("data-video-id").is_some_and(|v| !v.is_empty() && seen.insert(v.clone())))
        .collect()
}

fn bc_link(b: &BTreeMap<String, String>, page_url: &str) -> String {
    let account = b.get("data-account-id").filter(|a| !a.is_empty()).map(String::as_str).unwrap_or("876450612001");
    let player = b.get("playerid").filter(|p| !p.is_empty()).map(String::as_str).unwrap_or("default");
    smuggle_referer(&brightcove_url(account, player, &b["data-video-id"]), page_url)
}

/// One player block as a video: its signed HLS link if it has one, else Brightcove's player.
fn video(b: &BTreeMap<String, String>, page_url: &str, live: bool) -> Extracted {
    let id = b["data-video-id"].clone();
    match b.get("data-video-url").filter(|u| u.starts_with("http")) {
        Some(u) => {
            let title = b.get("data-title").map(|t| html_unescape(t)).filter(|t| !t.is_empty()).unwrap_or_else(|| id.clone());
            Extracted::Video(Media {
                id,
                title,
                extractor: if live { "bfmtv:live" } else { "bfmtv" }.into(),
                webpage_url: page_url.to_string(),
                uploader_id: b.get("data-account-id").cloned(),
                thumbnail: b.get("data-poster").filter(|p| !p.contains("placeholder")).cloned(),
                is_live: Some(live || b.get("data-type").is_some_and(|t| t == "live")),
                formats: vec![Format::hls("hls", u)],
                ..Default::default()
            })
        }
        None => Extracted::Url { url: bc_link(b, page_url) },
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (base, item) = split_item(url);
    let (k, id) = kind(&base).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page_url, html) = page(http, &base, "BFMTV", &[]).await?;
    let found = blocks(&html);
    if let Some(item) = item {
        let b = found.iter().find(|b| b["data-video-id"] == item).ok_or_else(|| ExtractError::unavailable("BFMTV: that video is no longer on the page"))?;
        return Ok(video(b, &page_url, false));
    }
    match k {
        Kind::Video | Kind::Live => {
            let b = found.first().ok_or_else(|| ExtractError::unavailable("BFMTV: no video on this page"))?;
            let mut out = video(b, &page_url, k == Kind::Live);
            if let Extracted::Video(m) = &mut out {
                if let Some(t) = meta(&html, &["og:title"]).filter(|_| k == Kind::Video || m.title == m.id) {
                    m.title = t;
                }
                m.description = meta(&html, &["og:description", "description"]);
            }
            Ok(out)
        }
        Kind::Article => {
            let entries = found
                .iter()
                .map(|b| Entry {
                    url: item_link(&base, &b["data-video-id"]),
                    id: Some(b["data-video-id"].clone()),
                    title: b.get("data-title").map(|t| html_unescape(t)).filter(|t| !t.is_empty()),
                    ..Default::default()
                })
                .collect();
            Ok(Extracted::Playlist(Playlist {
                id,
                title: meta(&html, &["og:title"]).unwrap_or_default(),
                extractor: "bfmtv:article".into(),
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
        assert_eq!(
            kind("https://www.bfmtv.com/politique/emmanuel-macron-l-islam-est-une-religion-qui-vit-une-crise-aujourd-hui-partout-dans-le-monde_VN-202010020146.html"),
            Some((Kind::Video, "202010020146".into()))
        );
        assert_eq!(
            kind("https://www.bfmtv.com/sante/covid-19-un-responsable-de-l-institut-pasteur-se-demande-quand-la-france-va-se-reconfiner_AV-202101060198.html").unwrap().0,
            Kind::Article
        );
        assert!(kind("https://www.bfmtv.com/international/pour-bolsonaro-le-bresil-est-en-faillite-mais-il-ne-peut-rien-faire_AD-202101060232.html").is_some());
        assert!(kind("https://rmc.bfmtv.com/actualites/societe/transports/ce-n-est-plus-tout-rentable_AV-202301100268.html").is_some());
        assert_eq!(kind("https://www.bfmtv.com/en-direct/"), Some((Kind::Live, "en-direct".into())));
        assert_eq!(kind("https://www.bfmtv.com/economie/en-direct/").unwrap().1, "economie/en-direct");
        assert!(kind("https://www.bfmtv.com/politique/").is_none());
        assert!(kind("https://www.example.com/x_VN-202010020146.html").is_none());
    }

    #[test]
    fn player_blocks() {
        let html = r#"<div id="p1" data-video-id="6196747868001" data-account-id="876450610001" data-video-url="https://edge.api.brightcove.com/playback/v1/accounts/876450610001/videos/6196747868001/master.m3u8?bcov_auth=x" data-title="Emmanuel Macron: &quot;L&#39;Islam&quot;"></div>
            <div data-video-id="6196747868001"></div><div class="x" data-video-id="42" playerid="pl"></div>"#;
        let b = blocks(html);
        assert_eq!(b.len(), 2);
        match video(&b[0], "https://www.bfmtv.com/x_VN-1.html", false) {
            Extracted::Video(m) => {
                assert_eq!(m.title, "Emmanuel Macron: \"L'Islam\"");
                assert_eq!(m.formats[0].protocol, crate::extract::Protocol::M3u8);
            }
            _ => panic!(),
        }
        match video(&b[1], "https://www.bfmtv.com/x_VN-1.html", false) {
            Extracted::Url { url } => assert!(url.starts_with("https://players.brightcove.net/876450612001/pl_default/index.html?videoId=42")),
            _ => panic!(),
        }
    }
}
