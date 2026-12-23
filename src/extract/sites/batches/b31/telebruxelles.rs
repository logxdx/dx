//! BX1 / Télé Bruxelles (`bx1.be/<section>/<slug>/`, `telebruxelles.be/...`): the page's player names a Wowza RTMP
//! stream (`file: "rtmp://host/vod/mp4:" + "name" + ".mp4"`, or `.../stream/live` for the live channel), read here as
//! its HLS and DASH links. bx1.be currently answers non-browser clients with a Cloudflare challenge (BLOCKED).

use super::common::{search, wowza_formats};
use crate::extract::util::{html_unescape, meta, path_parts};
use crate::extract::{ExtractError, Extracted, Http, Media, Result};

fn display_id(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    let h = u.host_str()?.trim_start_matches("www.");
    if h != "bx1.be" && h != "telebruxelles.be" {
        return None;
    }
    path_parts(url).last().cloned()
}

pub fn matches(url: &str) -> bool {
    display_id(url).is_some()
}

/// The RTMP link of the player setup, its `"+"` joins removed and the `rmtp` typo of live links fixed.
fn rtmp_url(html: &str) -> Option<String> {
    let raw = search(html, &[r#"file["']?\s*:\s*"(r(?:tm|mt)ps?://[^/]+/(?:vod/mp4:"\s*\+\s*"[^"]+"\s*\+\s*"\.mp4|stream/live))""#])?;
    let joined = regex::Regex::new(r#""\s*\+\s*""#).ok()?.replace_all(&raw, "").into_owned();
    Some(match joined.strip_prefix("rmtp") {
        Some(rest) => format!("rtmp{rest}"),
        None => joined,
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let display = display_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    // bx1.be's Cloudflare answers 403 with a "Just a moment..." challenge page.
    let (page_url, html) = http.get_text(url, &[]).await.map_err(|e| if e.code == "HTTP_FORBIDDEN" { ExtractError::blocked("bx1.be") } else { e })?;
    let rtmp = rtmp_url(&html).ok_or_else(|| ExtractError::unavailable("BX1: no video on this page"))?;
    let id = search(&html, &[r#"<article[^>]+\bid=["']post-(\d+)"#]).unwrap_or_else(|| display.clone());
    let title = search(&html, &[r"(?s)<h1[^>]*>(.+?)</h1>"])
        .map(|t| html_unescape(t.trim()))
        .filter(|t| !t.is_empty())
        .or_else(|| meta(&html, &["og:title"]))
        .unwrap_or_else(|| display.clone());
    Ok(Extracted::Video(Media {
        id,
        title,
        extractor: "TeleBruxelles".into(),
        webpage_url: page_url,
        description: meta(&html, &["og:description"]),
        is_live: Some(rtmp.contains("stream/live")),
        formats: wowza_formats(&rtmp),
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(display_id("http://bx1.be/news/que-risque-lauteur-dune-fausse-alerte-a-la-bombe/").as_deref(), Some("que-risque-lauteur-dune-fausse-alerte-a-la-bombe"));
        assert_eq!(display_id("https://bx1.be/dernier-jt/").as_deref(), Some("dernier-jt"));
        assert_eq!(display_id("https://bx1.be/lives/direct-tv/").as_deref(), Some("direct-tv"));
        assert!(!matches("https://bx1.be/"));
        assert!(!matches("https://example.be/news/x/"));
    }

    #[test]
    fn rtmp() {
        let vod = r#"file: "rtmp://dist.bx1.be/vod/mp4:" + "2017/01/abc" + ".mp4","#;
        assert_eq!(rtmp_url(vod).as_deref(), Some("rtmp://dist.bx1.be/vod/mp4:2017/01/abc.mp4"));
        let live = r#"'file': "rmtp://stream.bx1.be/stream/live""#;
        assert_eq!(rtmp_url(live).as_deref(), Some("rtmp://stream.bx1.be/stream/live"));
    }
}
