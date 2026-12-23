//! MEGA TV (megatv.com): a show page or article (`megatv.com/<section>/<id>/<slug>/`, `megatv.com/YYYY/MM/DD/<slug>/`)
//! whose `player_div_id` element carries the stream (`data-kwik_source`, HLS or a file), label, image and subtitles;
//! and the embed player (`megatv.com/embed/?p=<n>`), which is sent on to the page it shares.

use super::common::{attrs, clean_html, element_by_class, media, rx, search, start_tag_by_id};
use crate::extract::util::{date_from_unix, html_unescape, meta, query_param, unix_from_iso, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Result, Subtitle};
use std::collections::BTreeMap;

#[derive(Debug, PartialEq)]
enum Kind {
    /// id (None for a dated article), slug
    Page(Option<String>, String),
    Embed(String),
}

fn kind(url: &str) -> Option<Kind> {
    if let Some(p) = search(url, &[r"^(?:https?:)?//(?:www\.)?megatv\.com/embed/?\?p=(\d+)"]) {
        return Some(Kind::Embed(p));
    }
    let c = rx(r"^https?://(?:www\.)?megatv\.com/(?:\d{4}/\d{2}/\d{2}|[^/]+/(\d+))/([^/?#]+)").captures(url)?;
    Some(Kind::Page(c.get(1).map(|m| m.as_str().to_string()), c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// The player element's attributes, `data-` and `data-kwik_` prefixes dropped.
fn player_attrs(page: &str) -> BTreeMap<String, String> {
    let Some(tag) = start_tag_by_id(page, "player_div_id") else { return BTreeMap::new() };
    attrs(&tag)
        .into_iter()
        .filter(|(k, _)| k != "id")
        .map(|(k, v)| (rx(r"^data-(?:kwik_)?").replace(&k, "").into_owned(), v))
        .collect()
}

async fn page(http: &Http, url: &str, id: Option<String>, slug: &str) -> Result<Extracted> {
    let is_article = id.is_none();
    let (_, page) = http.get_text(url, &[]).await?;
    let pa = player_attrs(&page);
    let id = match id {
        Some(i) => i,
        None => search(&page, &[r#"<article[^>]*\sid=["']Article_(\d+)["']"#, r#"data_postid="(\d+)""#, r"\bpostid-(\d+)"])
            .or_else(|| pa.get("data_postid").cloned())
            .ok_or_else(|| ExtractError::parse("MEGA: no article id in the page"))?,
    };
    let source = pa.get("source").filter(|s| !s.is_empty()).ok_or_else(|| ExtractError::unavailable("MEGA: no video source in the page"))?;
    let title = pa.get("label").filter(|l| !l.trim().is_empty()).cloned().or_else(|| meta(&page, &["og:title"]).map(|t| t.trim_end_matches(" | MEGA TV").to_string())).unwrap_or_else(|| slug.to_string());
    let mut m = media("megatvcom", &id, title.trim(), url);
    m.description = element_by_class(&page, if is_article { "article-wrapper" } else { "story_content" })
        .map(|d| clean_html(&d))
        .filter(|d| !d.is_empty())
        .or_else(|| meta(&page, &["og:description"]));
    m.thumbnail = pa.get("image").cloned().or_else(|| meta(&page, &["og:image"]));
    m.timestamp = meta(&page, &["article:published_time"]).and_then(|t| unix_from_iso(&t));
    m.upload_date = m.timestamp.map(date_from_unix);
    m.formats = vec![if url_ext(source).as_deref() == Some("m3u8") { Format::hls("hls", source) } else { Format::http("http", source, "mp4") }];
    if let Some(s) = pa.get("subs").filter(|s| s.starts_with("http")) {
        m.subtitles.entry("und".into()).or_default().push(Subtitle { url: s.clone(), ext: url_ext(s).unwrap_or_else(|| "vtt".into()), name: None });
    }
    Ok(Extracted::Video(m))
}

async fn embed(http: &Http, url: &str) -> Result<Extracted> {
    let url = if url.starts_with("//") { format!("https:{url}") } else { url.to_string() };
    let (_, page) = http.get_text(&url, &[]).await?;
    let canonical = player_attrs(&page)
        .get("share_url")
        .cloned()
        .or_else(|| search(&page, &[r#"<link[^>]+rel=["']canonical["'][^>]+href=["']([^"']+)"#, r#"<link[^>]+href=["']([^"']+)["'][^>]+rel=["']canonical["']"#]).map(|h| html_unescape(&h)))
        .ok_or_else(|| ExtractError::parse("MEGA: canonical URL not found"))?;
    query_param(&canonical, "p").ok_or_else(|| ExtractError::parse("MEGA: the canonical URL has no post id"))?;
    let (resolved, _, _) = http.probe(&canonical, &[]).await?;
    Ok(Extracted::Url { url: resolved })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Page(id, slug) => page(http, url, id, &slug).await,
        Kind::Embed(_) => embed(http, url).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_player() {
        assert_eq!(kind("https://www.megatv.com/tvshows/527800/epeisodio-65-12/"), Some(Kind::Page(Some("527800".into()), "epeisodio-65-12".into())));
        assert_eq!(
            kind("https://www.megatv.com/2021/10/23/egkainia-gia-ti-nea-skini-omega-tou-dimotikou-theatrou-peiraia/"),
            Some(Kind::Page(None, "egkainia-gia-ti-nea-skini-omega-tou-dimotikou-theatrou-peiraia".into()))
        );
        assert_eq!(kind("https://www.megatv.com/embed/?p=2020520979"), Some(Kind::Embed("2020520979".into())));
        assert!(kind("https://www.megatv.com/").is_none());
        let page = "<div class=\"p\" id=\"player_div_id\" data_postid=\"527800\"\n data-share_url=\"https://www.megatv.com?p=534081\"\n data-kwik_source=\"https://x.msvdn.net/vod/a/playlist.m3u8\"\n data-kwik_label=\"Η Γη της Ελιάς\"\n data-kwik_subs=\"https://www.megatv.com/subs/S242/S242065.vtt\">";
        let a = player_attrs(page);
        assert_eq!(a["source"], "https://x.msvdn.net/vod/a/playlist.m3u8");
        assert_eq!(a["label"], "Η Γη της Ελιάς");
        assert_eq!(a["share_url"], "https://www.megatv.com?p=534081");
        assert_eq!(a["data_postid"], "527800");
        assert!(!a.contains_key("id"));
    }
}
