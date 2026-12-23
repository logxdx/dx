//! bTV Plus (`btvplus.bg/produkt/{predavaniya,seriali,novini}/<id>/...`): the page names its player config, whose
//! video.js setup lists the HLS sources. The site sits behind a Cloudflare challenge from many networks, which dx
//! answers with BLOCKED.

use super::common::{clean_html, element_by_class, js_object_after, media, search};
use crate::extract::util::{jstr, meta, url_join};
use crate::extract::{ExtractError, Extracted, Format, Http, Result};
use serde_json::Value;

fn video_id(url: &str) -> Option<String> {
    search(url, &[r"^https?://(?:www\.)?btvplus\.bg/produkt/(?:predavaniya|seriali|novini)/(\d+)"])
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// The HLS sources of the player config's `videojs("...", {...})` setup.
fn hls_sources(config: &str) -> Vec<String> {
    let Some(v) = js_object_after(config, r#"videojs\(["'][^"']+["'],"#) else { return Vec::new() };
    v["sources"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s: &Value| {
            let src = jstr(s, &["src"]).filter(|u| u.starts_with("http"))?;
            let ty = jstr(s, &["type"]).unwrap_or_default().to_ascii_lowercase();
            (ty.contains("mpegurl") || src.contains(".m3u8")).then_some(src)
        })
        .collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http.get_text(url, &[]).await?;
    let player = search(&page, &[r#"var\s+videoUrl\s*=\s*['"]([^'"]+)['"]"#]).ok_or_else(|| ExtractError::unavailable("bTV Plus: no player on the page"))?;
    let cfg = http.get_json(&url_join("https://btvplus.bg", &player), &[("Referer", url)]).await?;
    let config = jstr(&cfg, &["config"]).ok_or_else(|| ExtractError::parse("bTV Plus: no player config"))?;
    let srcs = hls_sources(&config);
    if srcs.is_empty() {
        return Err(ExtractError::unavailable("bTV Plus: the player has no stream (it may need a subscription)"));
    }
    let title = meta(&page, &["og:title"])
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .or_else(|| element_by_class(&page, "product-title").map(|t| clean_html(&t)))
        .unwrap_or_else(|| id.clone());
    let mut m = media("BTVPlus", &id, &title, url);
    m.formats = srcs.iter().map(|s| Format::hls("hls", s)).collect();
    m.thumbnail = meta(&page, &["og:image"]);
    m.description = meta(&page, &["og:description"]);
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_config() {
        assert_eq!(video_id("https://btvplus.bg/produkt/predavaniya/67271/btv-reporterite/btv-reporterite-12-07-2025-g").as_deref(), Some("67271"));
        assert_eq!(video_id("https://btvplus.bg/produkt/novini/67270/btv-novinite").as_deref(), Some("67270"));
        assert!(video_id("https://btvplus.bg/produkt/filmi/1/x").is_none());
        let cfg = r#"<script>var p = videojs("player_1", {autoplay: true, sources: [{src: "https://cdn/x.m3u8", type: "application/x-mpegURL"}, {src: "https://cdn/x.mp4", type: "video/mp4"}]});</script>"#;
        assert_eq!(hls_sources(cfg), vec!["https://cdn/x.m3u8".to_string()]);
    }
}
