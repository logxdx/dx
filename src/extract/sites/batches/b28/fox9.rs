//! FOX 9 Minneapolis-St. Paul (`fox9.com/news/<slug>`, `fox9.com/video/<id>`): videos on Anvato under the station's
//! web-player access key (requests signed as batch 28's Anvato copy does); a news page names its video's Anvato id
//! (`anvatoId`). Newer stories play Fox Media Cloud videos (`fmc-...` ids), whose HLS link (`mediaUrl`), title and
//! description are attributes of the page's player element.

use super::anvato;
use super::common::{attrs, page, re};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use std::sync::OnceLock;

const ANVACK: &str = "anvato_epfox_app_web_prod_b3373168e12f423f41504f207000188daf88251b";
/// The key's published request-signing secret (yt-dlp's `_ANVACK_TABLE`), from Anvato's web player.
const ANVACK_SECRET: &str = "GDKq1ixvX3MoBNdU5IOYmYa2DTUXYOozPjrCJnW7";

enum Kind {
    News,
    Video(String),
}

fn kind(url: &str) -> Option<Kind> {
    static NEWS: OnceLock<regex::Regex> = OnceLock::new();
    static VIDEO: OnceLock<regex::Regex> = OnceLock::new();
    if let Some(c) = re(&VIDEO, r"^https?://(?:www\.)?fox9\.com/video/(\d+)").captures(url) {
        return Some(Kind::Video(c[1].to_string()));
    }
    re(&NEWS, r"^https?://(?:www\.)?fox9\.com/news/[^/?&#]+").is_match(url).then_some(Kind::News)
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn anvato_id(html: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r#"anvatoId\s*[:=]\s*['"](\d+)"#).captures(html).map(|c| c[1].to_string())
}

/// A Fox Media Cloud video: the attributes of the page's first player element that has a `mediaUrl`.
fn media_cloud(html: &str, url: &str) -> Option<Media> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let a = re(&RE, r#"<div\b[^>]*\bmediaUrl="[^"]+"[^>]*>"#).find(html).map(|m| attrs(m.as_str()))?;
    let src = a.get("mediaurl").filter(|u| u.starts_with("http"))?;
    let id = a.get("anvatoid").or(a.get("externalid")).cloned().unwrap_or_else(|| url.rsplit('/').next().unwrap_or("").to_string());
    Some(Media {
        title: a.get("title").cloned().unwrap_or_else(|| id.clone()),
        id,
        extractor: "FOX9".into(),
        webpage_url: url.to_string(),
        description: a.get("description").map(|d| d.trim().to_string()).filter(|d| !d.is_empty()),
        thumbnail: a.get("poster").cloned(),
        formats: vec![if src.contains(".m3u8") { Format::hls("hls", src) } else { Format::http("mp4", src, "mp4") }],
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Video(id) => id,
        Kind::News => {
            let (_, html) = page(http, url, "FOX 9").await?;
            match anvato_id(&html) {
                Some(id) => id,
                None => {
                    let m = media_cloud(&html, url).ok_or_else(|| ExtractError::unavailable("FOX 9: no video on this page"))?;
                    // Many stories' `mediaUrl`s point at files no longer on the CDN (the player then finds the stream
                    // some other way, which dx doesn't follow yet).
                    if let Err(e) = http.get_text(&m.formats[0].url, &[]).await {
                        return Err(ExtractError::unavailable(format!("FOX 9: the page's Fox Media Cloud link is dead ({})", e.code)));
                    }
                    return Ok(Extracted::Video(m));
                }
            }
        }
    };
    let mut m = anvato::media(http, ANVACK, &id, ANVACK_SECRET).await?;
    m.extractor = "FOX9".into();
    m.webpage_url = url.to_string();
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert!(matches("https://www.fox9.com/news/black-bear-in-tree-draws-crowd-in-downtown-duluth-minnesota"));
        assert!(matches("https://www.fox9.com/video/314473"));
        assert!(!matches("https://www.fox9.com/weather"));
        assert_eq!(anvato_id(r#"<x anvatoId="314473" externalId="">"#).as_deref(), Some("314473"));
        assert_eq!(anvato_id(r#"{anvatoId:"314473"}"#).as_deref(), Some("314473"));
        assert_eq!(anvato_id(r#"<div anvatoId="fmc-xtd129phmxxe2i92">"#), None);
        let h = r#"<div data-x="1" title="Oldest &amp; stand" description="Desc " mediaUrl="https://d.cloudfront.net/ue2/mcvod/fmc-x/hls/v1_0/index.m3u8" anvatoId="fmc-x" class="vod-player-container">"#;
        let m = media_cloud(h, "https://www.fox9.com/news/a").unwrap();
        assert_eq!((m.id.as_str(), m.title.as_str(), m.description.as_deref()), ("fmc-x", "Oldest & stand", Some("Desc")));
        assert_eq!(m.formats[0].url, "https://d.cloudfront.net/ue2/mcvod/fmc-x/hls/v1_0/index.m3u8");
    }
}
