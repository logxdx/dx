//! DER SPIEGEL and manager magazin (`spiegel.de/.../<slug>-video-<n>.html`, `.../<slug>-a-<uuid>`): the page's JW
//! Player video (its `mediaId`), read from JW's feed under the page's title.

use super::common::jw_media;
use crate::extract::util::{host, meta, path_parts};
use crate::extract::{ExtractError, Extracted, Http, Result};
use regex::Regex;
use std::sync::OnceLock;

pub fn matches(url: &str) -> bool {
    page_id(url).is_some()
}

/// The article or video number (or UUID) at the end of the link.
fn page_id(url: &str) -> Option<String> {
    if !matches!(host(url).as_str(), "spiegel.de" | "manager-magazin.de") {
        return None;
    }
    let p = path_parts(url);
    if p.len() < 2 {
        return None;
    }
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"-([0-9]+|[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})(?:-embed|-iframe)?(?:\.html)?$").unwrap()
    });
    re.captures(p.last()?).map(|c| c[1].to_string())
}

/// The JW media id in the page's player config (`"mediaId":"..."`, often HTML-escaped).
fn media_id(html: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"(?:&#34;|&quot;|["'])mediaId(?:&#34;|&quot;|["'])\s*:\s*(?:&#34;|&quot;|["'])([A-Za-z0-9]{8})(?:&#34;|&quot;|["'])"#).unwrap());
    re.captures(html).map(|c| c[1].to_string())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (page, html) = http.get_text(url, &[]).await?;
    let id = media_id(&html).ok_or_else(|| ExtractError::unavailable("SPIEGEL: no video on this page"))?;
    let mut m = jw_media(http, &id, "spiegel", &page).await?;
    if let Some(t) = meta(&html, &["og:title"]) {
        m.title = t;
    }
    if m.description.as_deref().is_none_or(|d| d.trim().is_empty()) {
        m.description = meta(&html, &["og:description", "description"]);
    }
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_media_ids() {
        assert_eq!(page_id("http://www.spiegel.de/video/vulkan-tungurahua-in-ecuador-ist-wieder-aktiv-video-1259285.html").as_deref(), Some("1259285"));
        assert_eq!(
            page_id("https://www.spiegel.de/panorama/urteile-im-goldmuenzenprozess-haftstrafen-fuer-clanmitglieder-a-aae8df48-43c1-4c61-867d-23f0a2d254b7").as_deref(),
            Some("aae8df48-43c1-4c61-867d-23f0a2d254b7")
        );
        assert_eq!(page_id("http://www.spiegel.de/sport/sonst/badminton-wm-die-randsportart-soll-populaerer-werden-a-987092.html").as_deref(), Some("987092"));
        assert!(page_id("https://www.spiegel.de/politik/").is_none());
        assert!(page_id("https://www.example.de/video/x-video-1.html").is_none());
        assert_eq!(media_id("{&#34;mediaId&#34;:&#34;II0BUyxY&#34;,&#34;playerId&#34;:&#34;9QTGcSm3&#34;}").as_deref(), Some("II0BUyxY"));
        assert_eq!(media_id(r#"mediaId: '',"#), None);
        assert_eq!(media_id(r#"{"mediaId": "FMLessGS"}"#).as_deref(), Some("FMLessGS"));
    }
}
