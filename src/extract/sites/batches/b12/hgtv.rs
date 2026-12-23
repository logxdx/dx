//! HGTV.com show pages (`hgtv.com/shows/<show>/<page>`): the page's video module lists ThePlatform releases, given as
//! a playlist (each entry is played by the ThePlatform extractor).

use crate::extract::util::jstr;
use crate::extract::{Entry, ExtractError, Extracted, Http, Playlist, Result};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

fn re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^https?://(?:www\.)?hgtv\.com/shows/[^/]+/(?P<id>[^/?#&]+)").unwrap())
}

pub fn matches(url: &str) -> bool {
    re().is_match(url)
}

/// The first channel of the page's video module config.
fn config(page: &str) -> Option<Value> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let r = RE.get_or_init(|| {
        Regex::new(r#"(?s)data-(?:deferred-)?module=["']video["'][^>]*>.*?<script[^>]+type=["']text/x-config["'][^>]*>(.+?)</script"#).unwrap()
    });
    let v: Value = serde_json::from_str(r.captures(page)?[1].trim()).ok()?;
    v["channels"].get(0).cloned()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = re().captures(url).map(|c| c["id"].to_string()).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http.get_text(url, &[]).await.map_err(|e| match e.code {
        // Akamai's "Access Denied" page.
        "HTTP_FORBIDDEN" => ExtractError::blocked("hgtv.com"),
        _ => e,
    })?;
    let cfg = config(&page).ok_or_else(|| ExtractError::unavailable("HGTV: no videos on this page"))?;
    let entries = cfg["videos"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| {
            Some(Entry {
                url: jstr(v, &["releaseUrl"])?,
                title: jstr(v, &["title"]),
                duration: crate::extract::util::jnum(v, &["length"]),
                ..Default::default()
            })
        })
        .collect();
    Ok(Extracted::Playlist(Playlist {
        id: id.clone(),
        title: jstr(&cfg, &["title"]).unwrap_or(id),
        extractor: "hgtv.com:show".into(),
        webpage_url: url.into(),
        entries,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_config() {
        assert!(matches("http://www.hgtv.com/shows/flip-or-flop/flip-or-flop-full-episodes-season-4-videos"));
        assert!(matches("http://www.hgtv.com/shows/good-bones/episodes/an-old-victorian-house-gets-a-new-facelift"));
        assert!(!matches("https://www.hgtv.com/shows"));
        let page = r#"<div data-module="video" class="x"><script type="text/x-config">{"channels":[{"title":"Flip or Flop Full Episodes","videos":[{"releaseUrl":"https://link.theplatform.com/s/ip77QC/abc?mbr=true","title":"A"},{"title":"no link"}]}]}</script></div>"#;
        let c = config(page).unwrap();
        assert_eq!(jstr(&c, &["title"]).as_deref(), Some("Flip or Flop Full Episodes"));
        assert_eq!(c["videos"].as_array().unwrap().len(), 2);
    }
}
