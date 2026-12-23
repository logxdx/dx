//! Deutschlandfunk (`deutschlandfunk.de`): an article's audio (`<slug>-dlf-<8 hex>-100.html`) from its "Anhören"
//! button, and the multi-feed pages (`<slug>-<n>.html`: programmes, podcasts, topic pages) as playlists of every
//! audio button on them.

use super::common::{attrs, item_link, page, re, split_item};
use crate::extract::util::{meta, url_ext};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use std::collections::BTreeMap;
use std::sync::OnceLock;

/// The article page's 8-hex audio id.
fn audio_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"^https?://(?:www\.)?deutschlandfunk\.de/[\w-]+-dlf-([\da-f]{8})-100\.html").captures(url)?;
    Some(c[1].to_string())
}

/// A multi-feed page's id (`<slug>-<n>`), not an article.
fn corpus_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    if audio_id(url).is_some() {
        return None;
    }
    let c = re(&RE, r"^https?://(?:www\.)?deutschlandfunk\.de/([\w-]+-\d+)\.html").captures(url)?;
    Some(c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    audio_id(url).is_some() || corpus_id(split_item(url).0.as_str()).is_some()
}

/// Every audio button of the page, as its attributes.
fn buttons(html: &str) -> Vec<BTreeMap<String, String>> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r#"<button[^>]+alt="Anhören"[^>]+data-audio-diraid[^>]*>"#).find_iter(html).map(|m| attrs(m.as_str())).collect()
}

/// One button's audio.
fn button_media(a: &BTreeMap<String, String>, page_url: &str) -> Option<Media> {
    let id = a.get("data-audio-diraid")?.clone();
    let src = ["data-audio-download-src", "data-audio", "data-audioreference", "data-audio-src"]
        .iter()
        .filter_map(|k| a.get(*k))
        .find(|u| u.starts_with("http"))?
        .clone();
    let ext = url_ext(&src).unwrap_or_else(|| "mp3".into());
    let f = if ext == "m3u8" { Format::hls("hls", &src) } else { Format::http(&ext, &src, &ext).audio_only(if ext == "mp3" { "mp3" } else { "aac" }) };
    let title = ["data-audiotitle", "data-audio-title", "data-audio-download-tracking-title"].iter().find_map(|k| a.get(*k).filter(|t| !t.is_empty())).cloned();
    let num = |k: &str| a.get(k).and_then(|v| v.parse::<f64>().ok());
    let mut f = f;
    f.filesize = a.get("data-audio-size").and_then(|v| v.parse().ok());
    Some(Media {
        title: title.unwrap_or_else(|| id.clone()),
        id,
        extractor: "dlf".into(),
        webpage_url: a.get("data-link").filter(|l| l.starts_with("http")).cloned().unwrap_or_else(|| page_url.to_string()),
        duration: num("data-audioduration").or_else(|| num("data-audio-duration")),
        thumbnail: a.get("data-audioimage").filter(|u| u.starts_with("http")).cloned(),
        uploader: a.get("data-audio-producer").cloned(),
        channel: a.get("data-audio-series").cloned(),
        formats: vec![f],
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(id) = audio_id(url) {
        let (_, html) = page(http, url, "Deutschlandfunk").await?;
        let bs = buttons(&html);
        let a = bs.iter().find(|a| a.get("data-audio-diraid") == Some(&id)).or(bs.first());
        let mut m = a.and_then(|a| button_media(a, url)).ok_or_else(|| ExtractError::unavailable("Deutschlandfunk: no audio on this page"))?;
        m.id = id;
        m.webpage_url = url.to_string();
        return Ok(Extracted::Video(m));
    }
    let (base, item) = split_item(url);
    let id = corpus_id(&base).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = page(http, &base, "Deutschlandfunk").await?;
    let bs = buttons(&html);
    if let Some(item) = item {
        let a = bs.iter().find(|a| a.get("data-audio-diraid") == Some(&item)).ok_or_else(|| ExtractError::unavailable("Deutschlandfunk: that audio is no longer on the page"))?;
        return button_media(a, &base).map(Extracted::Video).ok_or_else(|| ExtractError::unavailable("Deutschlandfunk: no audio link"));
    }
    let mut seen = Vec::new();
    let mut entries = Vec::new();
    for a in &bs {
        let Some(m) = button_media(a, &base) else { continue };
        if seen.contains(&m.id) {
            continue;
        }
        seen.push(m.id.clone());
        let link = a.get("data-link").filter(|l| audio_id(l).as_deref() == Some(m.id.as_str())).cloned().unwrap_or_else(|| item_link(&base, &m.id));
        entries.push(Entry { url: link, id: Some(m.id.clone()), title: Some(m.title.clone()), duration: m.duration, uploader: m.uploader.clone() });
    }
    if entries.is_empty() {
        return Err(ExtractError::unavailable("Deutschlandfunk: no audio on this page"));
    }
    Ok(Extracted::Playlist(Playlist {
        id,
        title: meta(&html, &["og:title", "twitter:title"]).unwrap_or_else(|| "Deutschlandfunk".into()),
        extractor: "dlf:corpus".into(),
        webpage_url: base,
        uploader: None,
        entries,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_buttons() {
        let a = "https://www.deutschlandfunk.de/russische-athleten-kehren-zurueck-auf-die-sportbuehne-ein-gefaehrlicher-tueroeffner-dlf-d9cc1856-100.html";
        assert_eq!(audio_id(a).as_deref(), Some("d9cc1856"));
        assert_eq!(corpus_id(a), None);
        assert_eq!(corpus_id("https://www.deutschlandfunk.de/fechten-russland-belarus-ukraine-protest-100.html").as_deref(), Some("fechten-russland-belarus-ukraine-protest-100"));
        assert_eq!(corpus_id("https://www.deutschlandfunk.de/podcast-tolle-idee-100.html").as_deref(), Some("podcast-tolle-idee-100"));
        assert!(matches("https://www.deutschlandfunk.de/kommentar-116.html#dx-item=d9cc1856"));
        assert!(!matches("https://www.deutschlandfunk.de/"));
        assert!(!matches("https://www.deutschlandfunk.de/a/b-100.html"));
        let html = r#"<button title="Audio abspielen" alt="Anhören" type="button" data-audioreference="https://ondemand-mp3.dradio.de/file/a_d9cc1856.mp3" data-audio-diraid="d9cc1856" data-audioduration="291" data-audiotitle="Russische Athleten" data-audio-download-src="https://download.deutschlandfunk.de/file/a_d9cc1856.mp3" data-audio-size="4657925" data-link="https://www.deutschlandfunk.de/x-dlf-d9cc1856-100.html">"#;
        let bs = buttons(html);
        assert_eq!(bs.len(), 1);
        let m = button_media(&bs[0], "https://www.deutschlandfunk.de/kommentar-116.html").unwrap();
        assert_eq!(m.id, "d9cc1856");
        assert_eq!(m.title, "Russische Athleten");
        assert_eq!(m.duration, Some(291.0));
        assert_eq!(m.formats[0].url, "https://download.deutschlandfunk.de/file/a_d9cc1856.mp3");
        assert_eq!(m.formats[0].filesize, Some(4657925));
        assert!(m.formats[0].is_audio_only());
    }
}
