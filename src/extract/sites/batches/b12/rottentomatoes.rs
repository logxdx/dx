//! Rotten Tomatoes movie pages (`rottentomatoes.com/m/<movie>`), their video lists (`/trailers`, now `/videos`) and
//! single videos (`/trailers/<id>`, `/videos/<id>`): the page's `videos`/`heroVideos` JSON, whose HLS links are
//! ThePlatform (Fandango) releases.

use crate::extract::util::{html_unescape, jstr, meta, parse_duration};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

fn re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^https?://(?:www\.)?rottentomatoes\.com/m/(?P<playlist>[^/?#]+)(?:/(?P<tr>trailers|videos)(?:/(?P<id>\w+))?)?").unwrap())
}

pub fn matches(url: &str) -> bool {
    re().is_match(url)
}

/// The videos the page lists (its `videos` or `heroVideos` JSON).
fn videos(page: &str) -> Vec<Value> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let r = RE.get_or_init(|| Regex::new(r#"<script[^>]+\bid=["'](?:heroV|v)ideos["'][^>]*>"#).unwrap());
    let mut out = Vec::new();
    for m in r.find_iter(page) {
        if let Some(Value::Array(a)) = crate::extract::util::json_at(page, m.end()) {
            for v in a {
                if jstr(&v, &["publicId"]).is_some() && jstr(&v, &["file"]).is_some() && jstr(&v, &["type"]).as_deref() == Some("hls") {
                    if !out.iter().any(|o: &Value| o["publicId"] == v["publicId"]) {
                        out.push(v);
                    }
                }
            }
        }
    }
    out
}

fn media(v: &Value, url: &str) -> Media {
    let id = jstr(v, &["publicId"]).unwrap_or_default();
    Media {
        title: jstr(v, &["title"]).map(|t| html_unescape(&t)).unwrap_or_else(|| id.clone()),
        id,
        extractor: "RottenTomatoes".into(),
        webpage_url: url.into(),
        description: jstr(v, &["description"]).filter(|d| !d.is_empty()),
        duration: jstr(v, &["durationInSeconds"]).and_then(|d| d.parse().ok()).or_else(|| jstr(v, &["duration"]).and_then(|d| parse_duration(&d))),
        thumbnail: jstr(v, &["image"]),
        formats: vec![Format::hls("hls", &jstr(v, &["file"]).unwrap_or_default())],
        ..Default::default()
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let c = re().captures(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let playlist_id = match c.name("tr") {
        Some(_) => format!("{}-trailers", &c["playlist"]),
        None => c["playlist"].to_string(),
    };
    let (_, page) = http.get_text(url, &[]).await?;
    let mut list = videos(&page);
    let base = format!("https://www.rottentomatoes.com/m/{}/videos", &c["playlist"]);
    // A movie's page no longer lists its videos; its videos page does.
    if list.is_empty() && c.name("tr").is_none() {
        if let Ok((_, p)) = http.get_text(&base, &[]).await {
            list = videos(&p);
        }
    }
    if let Some(id) = c.name("id") {
        let v = list.iter().find(|v| jstr(v, &["publicId"]).as_deref() == Some(id.as_str())).ok_or_else(|| ExtractError::unavailable("Rotten Tomatoes: video not on this page"))?;
        return Ok(Extracted::Video(media(v, url)));
    }
    static TITLE: OnceLock<Regex> = OnceLock::new();
    let title = TITLE
        .get_or_init(|| Regex::new(r#"(?s)class="[^"]*\bscoreboard__title\b[^"]*"[^>]*>(.*?)<|<rt-text[^>]+slot="title"[^>]*context="heading"[^>]*>([^<]+)"#).unwrap())
        .captures(&page)
        .and_then(|c| c.get(1).or(c.get(2)).map(|m| html_unescape(m.as_str().trim())))
        .filter(|t| !t.is_empty())
        // The videos page's og:title names a list of other films, not this one.
        .or_else(|| meta(&page, &["og:title"]).filter(|_| c.name("tr").is_none()).map(|t| t.trim_end_matches(" | Rotten Tomatoes").to_string()))
        .unwrap_or_else(|| playlist_id.clone());
    let entries = list
        .iter()
        .filter_map(|v| {
            let id = jstr(v, &["publicId"])?;
            Some(Entry { url: format!("{base}/{id}"), title: jstr(v, &["title"]).map(|t| html_unescape(&t)), id: Some(id), ..Default::default() })
        })
        .collect();
    Ok(Extracted::Playlist(Playlist { id: playlist_id, title, extractor: "RottenTomatoes".into(), webpage_url: url.into(), entries, ..Default::default() }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_page() {
        let c = re().captures("https://www.rottentomatoes.com/m/toy_story_3/trailers/VycaVoBKhGuk").unwrap();
        assert_eq!((&c["playlist"], &c["tr"], &c["id"]), ("toy_story_3", "trailers", "VycaVoBKhGuk"));
        assert!(re().captures("http://www.rottentomatoes.com/m/toy_story_3").unwrap().name("tr").is_none());
        assert!(re().captures("http://www.rottentomatoes.com/m/toy_story_3/trailers").unwrap().name("id").is_none());
        assert!(matches("https://www.rottentomatoes.com/m/toy_story_3/videos/VycaVoBKhGuk"));
        assert!(!matches("https://www.rottentomatoes.com/tv/the_bear"));
        let page = r#"<script id="videos" type="application/json">[{"file":"https://link.theplatform.com/s/NGweTC/media/VycaVoBKhGuk?formats=M3U+none","type":"hls","publicId":"VycaVoBKhGuk","title":"Toy Story 3: Trailer 2","durationInSeconds":"149.941"},{"file":"x","type":"mp4","publicId":"b"}]</script>"#;
        let v = videos(page);
        assert_eq!(v.len(), 1);
        let m = media(&v[0], "u");
        assert_eq!((m.id.as_str(), m.title.as_str(), m.duration), ("VycaVoBKhGuk", "Toy Story 3: Trailer 2", Some(149.941)));
    }
}
