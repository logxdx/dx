//! GB News (`gbnews.com`, `gbnews.uk`): clips, features and the live stream. The page's `simplestream` player
//! element names the Simplestream video (`data-uvid`, `data-key`, `data-type`); Simplestream's player API gives the
//! API host, whose stream endpoint answers the HLS manifest (or a DRM flag).

use super::common::{attrs, get_status, is_challenge, re};
use crate::extract::util::{jstr, meta};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use std::collections::BTreeMap;
use std::sync::OnceLock;

const SSMP: &str = "https://mm-v2.simplestream.com/ssmp/api.php";

fn display_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"^https?://(?:www\.)?gbnews\.(?:uk|com)/(?:\w+/)?([^#?]+)").captures(url)?;
    let id = c[1].trim_end_matches('/');
    let last = id.rsplit('/').next().unwrap_or(id);
    (!last.is_empty()).then(|| last.to_string())
}

pub fn matches(url: &str) -> bool {
    display_id(url).is_some()
}

/// The attributes of the page's main Simplestream player (not the sidebar's).
fn player(html: &str) -> Option<BTreeMap<String, String>> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r#"(?s)<[a-zA-Z][^>]*\bclass\s*=\s*["'][^"']*\bsimplestream\b[^"']*["'][^>]*>"#)
        .find_iter(html)
        .map(|m| attrs(m.as_str()))
        .filter(|a| !a.get("class").is_some_and(|c| c.contains("sidebar")) && a.contains_key("data-uvid"))
        .last()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let display = display_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (status, _, html) = get_status(http, url, &[]).await?;
    match status {
        200..=299 if !is_challenge(&html) => {}
        403 if !is_challenge(&html) => {
            return Err(ExtractError::new("HTTP_FORBIDDEN", "GB News refused the page (the site turns some regions away; try --proxy)"))
        }
        404 | 410 => return Err(ExtractError::unavailable("GB News: page not found")),
        s if s < 300 || s == 403 => return Err(ExtractError::blocked("GB News")),
        s => return Err(ExtractError::new("HTTP_STATUS", format!("GB News: the page answered {s}"))),
    }
    let p = player(&html).ok_or_else(|| ExtractError::unavailable("GB News: no video on this page"))?;
    let data_id = p.get("data-id").filter(|s| !s.is_empty()).map(String::as_str).unwrap_or("GB003");
    let env = p.get("data-env").filter(|s| !s.is_empty()).map(String::as_str).unwrap_or("production");
    let ss = http.get_json(&format!("{SSMP}?id={data_id}&env={env}"), &[]).await?;
    let host = jstr(&ss, &["response", "api_hostname"])
        .filter(|h| h.starts_with("http"))
        .ok_or_else(|| ExtractError::parse("GB News: no Simplestream API host"))?;
    let uvid = p.get("data-uvid").cloned().unwrap_or_default();
    let kind = match p.get("data-type").map(String::as_str) {
        None | Some("") | Some("vod") => "show",
        Some(t) => t,
    };
    let key = p.get("data-key").cloned().unwrap_or_default();
    let stream = http
        .get_json(&format!("{}/api/{kind}/stream/{uvid}?key={}&platform=safari", host.trim_end_matches('/'), crate::extract::util::enc(&key)), &[])
        .await?;
    if stream.get("drm").is_some_and(|d| !d.is_null() && d != false) {
        return Err(ExtractError::drm("GB News"));
    }
    let src = jstr(&stream, &["response", "stream"])
        .filter(|s| s.starts_with("http"))
        .ok_or_else(|| ExtractError::unavailable("GB News: no stream for this video"))?;
    let is_live = kind == "live";
    Ok(Extracted::Video(Media {
        id: uvid.clone(),
        title: meta(&html, &["og:title", "twitter:title"]).unwrap_or_else(|| display.clone()),
        extractor: "GBNews".into(),
        webpage_url: url.into(),
        description: meta(&html, &["og:description", "description"]),
        thumbnail: meta(&html, &["og:image"]),
        is_live: Some(is_live),
        formats: vec![Format::hls("hls", &src)],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_player() {
        assert_eq!(display_id("https://www.gbnews.com/news/bbc-claudine-gay-harvard-university-antisemitism-row").as_deref(), Some("bbc-claudine-gay-harvard-university-antisemitism-row"));
        assert_eq!(display_id("https://www.gbnews.uk/watchlive").as_deref(), Some("watchlive"));
        assert_eq!(display_id("https://www.gbnews.com/royal/a/b-c/").as_deref(), Some("b-c"));
        assert!(!matches("https://www.gbnews.com/"));
        let html = r#"<div class="simplestream sidebar" data-uvid="1"></div><div class="widget simplestream" data-id="GB003" data-uvid="52264136" data-key="k" data-type="vod"></div>"#;
        let p = player(html).unwrap();
        assert_eq!(p["data-uvid"], "52264136");
        assert_eq!(p["data-key"], "k");
    }
}
