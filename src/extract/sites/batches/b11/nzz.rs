//! NZZ (`nzz.ch/...-ld.<id>`): the JW Player videos of an article, found in its JSON-LD (`VideoObject`s whose files
//! are on `cdn.jwplayer.com`) or the older `jw-video-jw` player scripts, as a playlist of JW Player media that dx's JW
//! Player extractor reads.

use crate::extract::util::{host, json_ld, jstr, meta, parse_duration, path_parts};
use crate::extract::{Entry, ExtractError, Extracted, Http, Playlist, Result};
use regex::Regex;

fn page_id(url: &str) -> Option<String> {
    if host(url) != "nzz.ch" {
        return None;
    }
    let last = path_parts(url).pop()?;
    let (slug, id) = last.rsplit_once("-ld.")?;
    (!slug.is_empty() && !id.is_empty() && id.chars().all(|c| c.is_ascii_digit())).then(|| id.to_string())
}

pub fn matches(url: &str) -> bool {
    page_id(url).is_some()
}

/// The JW media id in a JW link (`cdn.jwplayer.com/videos/<id>-<x>.mp4`, `/v2/media/<id>`, `/previews/<id>`).
fn jw_id(u: &str) -> Option<String> {
    Regex::new(r"(?:jwplayer\.com|jwplatform\.com)/(?:videos|v2/media|previews|manifests|players)/([A-Za-z0-9]{8})\b").unwrap().captures(u).map(|c| c[1].to_string())
}

/// (JW media id, title, duration) of every video on the page, in order.
fn videos(html: &str) -> Vec<(String, Option<String>, Option<f64>)> {
    let mut out: Vec<(String, Option<String>, Option<f64>)> = Vec::new();
    for v in json_ld(html) {
        if v["@type"].as_str() != Some("VideoObject") {
            continue;
        }
        let Some(id) = jstr(&v, &["contentUrl"]).or_else(|| jstr(&v, &["embedUrl"])).and_then(|u| jw_id(&u)) else { continue };
        if !out.iter().any(|(i, _, _)| *i == id) {
            out.push((id, jstr(&v, &["name"]), jstr(&v, &["duration"]).and_then(|d| parse_duration(&d))));
        }
    }
    // Older pages: `<script data-hid="jw-video-jw...">var settings = {... "mediaid": "..."}`.
    let script = Regex::new(r#"(?s)<script[^>]* data-hid="jw-video-jw[^>]+>(.+?)</script>"#).unwrap();
    let media = Regex::new(r#"["']?(?:mediaid|mediaId|playlist)["']?\s*:\s*["'](?:https?://cdn\.jwplayer\.com/v2/media/)?([A-Za-z0-9]{8})["']"#).unwrap();
    for c in script.captures_iter(html) {
        if let Some(m) = media.captures(&c[1]) {
            let id = m[1].to_string();
            if !out.iter().any(|(i, _, _)| *i == id) {
                out.push((id, None, None));
            }
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = page_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (final_url, html) = http.get_text(url, &[]).await?;
    let entries: Vec<Entry> = videos(&html)
        .into_iter()
        .map(|(mid, title, duration)| Entry { url: format!("https://cdn.jwplayer.com/v2/media/{mid}"), id: Some(mid), title, duration, ..Default::default() })
        .collect();
    if entries.is_empty() {
        return Err(ExtractError::unavailable("NZZ: no video on this page"));
    }
    Ok(Extracted::Playlist(Playlist {
        id: id.clone(),
        title: meta(&html, &["og:title", "twitter:title"]).unwrap_or(id),
        extractor: "NZZ".into(),
        webpage_url: final_url,
        entries,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_videos() {
        assert_eq!(page_id("http://www.nzz.ch/zuerich/gymizyte/gymizyte-schreiben-schueler-heute-noch-diktate-ld.9153").as_deref(), Some("9153"));
        assert_eq!(page_id("https://www.nzz.ch/video/nzz-standpunkte/cvp-auf-der-suche-nach-dem-mass-der-mitte-ld.1368112").as_deref(), Some("1368112"));
        assert!(page_id("https://www.nzz.ch/zuerich").is_none());
        let html = r#"<script type="application/ld+json">{"@type":"VideoObject","name":"CVP","contentUrl":"https://cdn.jwplayer.com/videos/F11bI0iW-EhTDc4s5.mp4","duration":"PT0H50M47S"}</script>
            <script type="application/ld+json">[{"@type":"VideoObject","name":"B","contentUrl":"https://cdn.jwplayer.com/videos/OMWi4K31-aSRX9V0s.mp4"},{"@type":"NewsArticle"}]</script>"#;
        let v = videos(html);
        assert_eq!(v.len(), 2);
        assert_eq!((v[0].0.as_str(), v[0].1.as_deref(), v[0].2), ("F11bI0iW", Some("CVP"), Some(3047.0)));
        assert_eq!(v[1].0, "OMWi4K31");
    }
}
