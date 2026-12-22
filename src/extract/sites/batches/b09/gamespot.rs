//! GameSpot videos, articles and reviews (`gamespot.com/{videos,articles,reviews}/<slug>/<n>-<id>/`, `videos/embed/
//! <id>/`): the page's `data-video` player data (HLS and DASH). GameSpot sits behind a Cloudflare challenge, which dx
//! answers with BLOCKED (`--cookies` from a browser session helps).

use crate::extract::util::{host, html_unescape, jstr, meta, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

fn page_id(url: &str) -> Option<String> {
    if host(url) != "gamespot.com" {
        return None;
    }
    let p = path_parts(url);
    let ps: Vec<&str> = p.iter().map(String::as_str).collect();
    let digits = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
    match ps.as_slice() {
        ["videos", "embed", id, ..] if digits(id) => Some(id.to_string()),
        [kind, _, nid, ..] if matches!(*kind, "videos" | "articles" | "reviews") => {
            let (_, id) = nid.split_once('-')?;
            digits(id).then(|| id.to_string())
        }
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    page_id(url).is_some()
}

fn data_video(html: &str) -> Option<Value> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"data-video=(["'])(\{.*?\})["']"#).unwrap());
    let c = re.captures(html)?;
    serde_json::from_str(&html_unescape(&c[2])).ok()
}

fn formats(dv: &Value) -> Vec<Format> {
    let s = &dv["videoStreams"];
    let mut out = Vec::new();
    if let Some(u) = jstr(s, &["adaptive_stream"]) {
        out.push(Format::hls("hls", &u));
    }
    if let Some(u) = jstr(s, &["adaptive_dash"]) {
        out.push(Format::dash("dash", &u));
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = page_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page_url, html) = http.get_text(url, &[]).await?;
    let dv = data_video(&html).ok_or_else(|| ExtractError::unavailable("GameSpot: no video on this page"))?;
    let formats = formats(&dv);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("GameSpot: no streams for this video"));
    }
    let title = jstr(&dv, &["title"]).map(|t| url::form_urlencoded::parse(format!("t={}", t.replace('+', "%2B")).as_bytes()).next().map(|(_, v)| v.into_owned()).unwrap_or(t));
    let thumb = meta(&html, &["og:image"]);
    Ok(Extracted::Video(Media {
        id: jstr(&dv, &["guid"]).unwrap_or(id.clone()),
        title: title.unwrap_or(id),
        extractor: "gamespot".into(),
        webpage_url: page_url,
        description: meta(&html, &["description"]),
        thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), width: None, height: None }).collect(),
        thumbnail: thumb,
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_data() {
        assert_eq!(page_id("http://www.gamespot.com/videos/arma-3-community-guide-sitrep-i/2300-6410818/").as_deref(), Some("6410818"));
        assert_eq!(page_id("https://www.gamespot.com/videos/embed/6439218/").as_deref(), Some("6439218"));
        assert_eq!(page_id("https://www.gamespot.com/reviews/gears-of-war-review/1900-6161188/").as_deref(), Some("6161188"));
        assert!(!matches("https://www.gamespot.com/games/x/"));
        let html = r#"<div data-video='{"title":"Now%20Playing%20-%20The%20Witcher","guid":"gs-2300-6424837","videoStreams":{"adaptive_stream":"https://v/a.m3u8","adaptive_dash":"https://v/a.mpd"}}'></div>"#;
        let dv = data_video(html).unwrap();
        assert_eq!(jstr(&dv, &["guid"]).as_deref(), Some("gs-2300-6424837"));
        assert_eq!(formats(&dv).len(), 2);
    }
}
