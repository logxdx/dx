//! Universal Music Deutschland videos (`universal-music.de/<artist>/videos/<slug>-<id>`): the page's JSON-LD
//! `VideoObject` gives the metadata; `hls.universal-music.de/get?id=<id>` redirects to the signed HLS playlist.

use super::common::{clean_html, page, re, set_time};
use crate::extract::util::{json_ld, jstr, meta, parse_duration, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use std::sync::OnceLock;

fn video_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?universal-music\.de/[^/?#]+/videos/[^/?#]+-(\d+)(?:[/?#]|$)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// The page's description paragraphs (class `_3Y0Lj`; the JSON-LD one repeats the title).
fn description(html: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let parts: Vec<String> = re(&RE, r#"(?s)<p[^>]+class="_3Y0Lj"[^>]*>(.*?)</p>"#).captures_iter(html).map(|c| clean_html(&c[1])).filter(|s| !s.is_empty()).collect();
    (!parts.is_empty()).then(|| parts.join("\n"))
}

/// The signed HLS playlist `get?id=` redirects to (its variants are relative to it).
async fn playlist(http: &Http, id: &str) -> Result<String> {
    let get = format!("https://hls.universal-music.de/get?id={id}");
    let r = http
        .no_redirect_client()
        .get(&get)
        .header("User-Agent", &http.user_agent)
        .send()
        .await
        .map_err(|e| ExtractError::new("NETWORK", format!("Universal Music: {e}")))?;
    match r.headers().get("location").and_then(|l| l.to_str().ok()) {
        Some(l) => Ok(crate::extract::util::url_join(&get, l)),
        None if r.status().is_success() => Ok(get),
        None => Err(ExtractError::unavailable(format!("Universal Music: the stream answered {}", r.status()))),
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page_url, html) = page(http, url, "Universal Music").await?;
    let ld = json_ld(&html).into_iter().find(|v| v["@type"] == "VideoObject").unwrap_or_default();
    let mut m = Media {
        title: jstr(&ld, &["name"]).or_else(|| meta(&html, &["og:title"])).unwrap_or_else(|| id.clone()),
        id: id.clone(),
        extractor: "umg:de".into(),
        webpage_url: page_url,
        description: description(&html),
        uploader: meta(&html, &["umg-artist-screenname"]).filter(|s| !s.is_empty()),
        duration: jstr(&ld, &["duration"]).and_then(|d| parse_duration(&d)),
        thumbnail: jstr(&ld, &["thumbnailUrl"]),
        formats: vec![Format::hls("hls", &playlist(http, &id).await?)],
        ..Default::default()
    };
    set_time(&mut m, jstr(&ld, &["uploadDate"]).and_then(|d| unix_from_iso(&d)));
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(video_id("https://www.universal-music.de/sido/videos/jedes-wort-ist-gold-wert-457803").as_deref(), Some("457803"));
        assert_eq!(video_id("https://www.universal-music.de/alexander-eder/videos/der-doktor-hat-gesagt-609533").as_deref(), Some("609533"));
        assert!(!matches("https://www.universal-music.de/sido/videos"));
        assert_eq!(description(r#"<p class="_3Y0Lj">Im <b>Jahr</b></p><p class="_3Y0Lj">Zwei</p>"#).as_deref(), Some("Im Jahr\nZwei"));
    }
}
