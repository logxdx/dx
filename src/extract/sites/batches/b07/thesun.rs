//! The Sun (`thesun.co.uk/<section>/<n>/<slug>/`, `the-sun.com/...`): the article's Brightcove videos
//! (`<video data-video-id-pending=...>` and `<video-js data-video-id=...>`), a playlist of Brightcove player links. The
//! Sun answers a browser User-Agent from a non-browser client with a device check, so dx asks as `dx/<version>`.

use super::common::{attrs, brightcove_url, page, DX_UA};
use crate::extract::util::{meta, path_parts, smuggle_referer};
use crate::extract::{Entry, ExtractError, Extracted, Http, Playlist, Result};
use regex::Regex;
use std::sync::OnceLock;

pub fn matches(url: &str) -> bool {
    article_id(url).is_some()
}

fn article_id(url: &str) -> Option<String> {
    if !matches!(crate::extract::util::host(url).as_str(), "thesun.co.uk" | "the-sun.com" | "thesun.com" | "the-sun.co.uk") {
        return None;
    }
    let p = path_parts(url);
    let id = p.get(1)?;
    (!id.is_empty() && id.chars().all(|c| c.is_ascii_digit())).then(|| id.clone())
}

/// Brightcove (account, player, video) of every player in the page, in order.
fn videos(html: &str) -> Vec<(String, String, String)> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"(?s)<video(?:-js)?\b[^>]+\bdata-video-id(?:-pending)?\s*=[^>]+>"#).unwrap());
    let mut out: Vec<(String, String, String)> = Vec::new();
    for m in re.find_iter(html) {
        let a = attrs(m.as_str());
        let Some(id) = a.get("data-video-id-pending").or(a.get("data-video-id")).filter(|v| !v.is_empty()) else { continue };
        if out.iter().any(|(_, _, v)| v == id) {
            continue;
        }
        let account = a.get("data-account").filter(|x| !x.is_empty()).cloned().unwrap_or_else(|| "5067014667001".into());
        let player = a.get("data-player").filter(|x| !x.is_empty()).cloned().unwrap_or_else(|| "default".into());
        out.push((account, player, id.clone()));
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = article_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page_url, html) = page(http, url, "The Sun", &[("User-Agent", DX_UA)]).await?;
    let entries: Vec<Entry> = videos(&html)
        .into_iter()
        .map(|(a, p, v)| Entry { url: smuggle_referer(&brightcove_url(&a, &p, &v), &page_url), id: Some(v), ..Default::default() })
        .collect();
    if entries.is_empty() {
        return Err(ExtractError::unavailable("The Sun: no video in this article"));
    }
    Ok(Extracted::Playlist(Playlist {
        id,
        title: meta(&html, &["og:title"]).unwrap_or_default(),
        extractor: "thesun".into(),
        webpage_url: page_url,
        entries,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_players() {
        assert_eq!(
            article_id("https://www.thesun.co.uk/tvandshowbiz/2261604/orlando-bloom-and-katy-perry-post-adorable-instagram-video-together-celebrating-thanksgiving-after-split-rumours/").as_deref(),
            Some("2261604")
        );
        assert_eq!(article_id("https://www.the-sun.com/entertainment/7611415/1000lb-sisters-fans-rip-amy-dangerous-health-decision/").as_deref(), Some("7611415"));
        assert!(article_id("https://www.thesun.co.uk/tvandshowbiz/").is_none());
        let html = r#"<video id="v1" data-account="5067014667001" data-player="6KsL7lUj2" data-video-id-pending="5570940704001" muted></video>
            <video-js id="v2" data-video-id="5569781215001" data-account="5067014667001" data-player="6KsL7lUj2"></video-js>
            <video data-video-id-pending="5570940704001"></video>"#;
        let v = videos(html);
        assert_eq!(v.len(), 2);
        assert_eq!(v[0], ("5067014667001".into(), "6KsL7lUj2".into(), "5570940704001".into()));
        assert_eq!(v[1].2, "5569781215001");
    }
}
