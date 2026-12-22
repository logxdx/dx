//! SproutVideo (`videos.sproutvideo.com/embed/<id>/<token>`, and `<account>.vids.io/videos/<id>/<slug>` pages):
//! the player's base64 `dat` blob. The MP4 files the owner allowed downloading are offered directly. The HLS stream
//! needs a CloudFront signature appended to every segment and key request, which dx's HLS downloader doesn't do, so a
//! video without downloads answers UNSUPPORTED_URL with that reason. Pages with a SproutVideo iframe are sent here by
//! `generic` with the page as Referer (embeds are often limited to their site).

use crate::extract::util::{base64_decode, host, html_unescape, jnum, jstr, path_parts, smuggle_referer, unsmuggle_referer};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle, Thumbnail};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

pub fn matches(url: &str) -> bool {
    embed_id(url).is_some() || vids_io(url)
}

fn embed_id(url: &str) -> Option<String> {
    if host(url) != "videos.sproutvideo.com" {
        return None;
    }
    let p = path_parts(url);
    if p.first().map(String::as_str) != Some("embed") || p.len() < 3 {
        return None;
    }
    p.get(1).filter(|i| i.chars().all(|c| c.is_ascii_hexdigit())).cloned()
}

fn vids_io(url: &str) -> bool {
    let h = host(url);
    let p = path_parts(url);
    h.ends_with(".vids.io") && p.first().map(String::as_str) == Some("videos") && p.len() >= 2
}

fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).expect("valid regex"))
}

/// The player's data blob.
fn player_data(html: &str) -> Option<Value> {
    static DAT: OnceLock<Regex> = OnceLock::new();
    let c = re(&DAT, r#"(?:window\.|(?:var|const|let)\s+)(?:dat|(?:player|video)Info|)\s*=\s*["']([A-Za-z0-9+/=]+)["'];"#).captures(html)?;
    serde_json::from_slice(&base64_decode(&c[1])?).ok()
}

/// The embed iframe on a vids.io page.
fn embed_in_page(html: &str) -> Option<String> {
    static IFRAME: OnceLock<Regex> = OnceLock::new();
    re(&IFRAME, r#"(?:https?:)?//videos\.sproutvideo\.com/embed/[0-9a-f]+/[0-9a-f]+[^"'\s<>]*"#)
        .find(html)
        .map(|m| crate::extract::util::abs_url(&html_unescape(m.as_str())))
}

const QUALITIES: &[&str] = &["sd", "hd", "uhd", "source"];

fn download_formats(d: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    for (k, v) in d["downloads"].as_object().into_iter().flatten() {
        let Some(u) = v.as_str().filter(|u| u.starts_with("http")) else { continue };
        let mut f = Format::http(k, u, "mp4");
        f.preference = Some(QUALITIES.iter().position(|q| q == k).map(|i| i as i32).unwrap_or(0));
        if d.get("has_audio").and_then(Value::as_bool) == Some(false) {
            f.acodec = Some("none".into());
        }
        out.push(f);
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (url, embedder) = unsmuggle_referer(url);
    if embed_id(&url).is_none() {
        let (page_url, html) = http.get_text(&url, &[]).await.map_err(|e| {
            if e.code == "HTTP_FORBIDDEN" {
                ExtractError::login("SproutVideo: this video is password-protected")
            } else {
                e
            }
        })?;
        let e = embed_in_page(&html).ok_or_else(|| ExtractError::unavailable("SproutVideo: no player on this page"))?;
        return Ok(Extracted::Url { url: smuggle_referer(&e, &page_url) });
    }
    let id = embed_id(&url).unwrap_or_default();
    let mut h: Vec<(&str, &str)> = Vec::new();
    if let Some(r) = &embedder {
        h.push(("Referer", r));
    }
    let (_, html) = http.get_text(&url, &h).await?;
    let d = player_data(&html).ok_or_else(|| {
        if html.contains("password") {
            ExtractError::login("SproutVideo: this video is password-protected")
        } else {
            ExtractError::unavailable("SproutVideo: no player data (removed, or limited to the site that embeds it)")
        }
    })?;
    if jstr(&d, &["videoUid"]).as_deref() != Some(id.as_str()) {
        return Err(ExtractError::unavailable("SproutVideo answered with another video's data (embed limited to its site?)"));
    }
    let formats = download_formats(&d);
    if formats.is_empty() {
        return Err(ExtractError::new(
            "UNSUPPORTED_URL",
            "SproutVideo: this video is only streamed (HLS with a signature on every segment, which dx doesn't add) and the owner didn't allow downloads",
        ));
    }
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for s in d["subtitleData"].as_array().into_iter().flatten() {
        let Some(src) = jstr(s, &["src"]) else { continue };
        subtitles.entry(jstr(s, &["srclang"]).unwrap_or_else(|| "en".into())).or_default().push(Subtitle { url: src, ext: "vtt".into(), name: jstr(s, &["label"]) });
    }
    let thumb = jstr(&d, &["posterframe_url"]);
    let mut headers = BTreeMap::new();
    headers.insert("Referer".to_string(), url.clone());
    headers.insert("Origin".to_string(), "https://videos.sproutvideo.com".to_string());
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(&d, &["title"]).unwrap_or_else(|| id.clone()),
        extractor: "sproutvideo".into(),
        webpage_url: url.clone(),
        duration: jnum(&d, &["duration"]),
        thumbnail: thumb.clone(),
        thumbnails: thumb.map(|url| vec![Thumbnail { url, width: None, height: None }]).unwrap_or_default(),
        formats,
        subtitles,
        http_headers: headers,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links_and_data() {
        assert_eq!(embed_id("https://videos.sproutvideo.com/embed/4c9dddb01910e3c9c4/0fc24387c4f24ee3").as_deref(), Some("4c9dddb01910e3c9c4"));
        assert!(matches("https://how-to-video.vids.io/videos/799cd8b11c10efc1f0/how-to-video-live-streaming"));
        assert!(!matches("https://sproutvideo.com/pricing"));
        // {"videoUid":"ab12","title":"T"}
        let html = r#"<script>var dat = 'eyJ2aWRlb1VpZCI6ImFiMTIiLCJ0aXRsZSI6IlQifQ==';</script>"#;
        assert_eq!(jstr(&player_data(html).unwrap(), &["title"]).as_deref(), Some("T"));
        let page = r#"<iframe src="//videos.sproutvideo.com/embed/799cd8b11c10efc1f0/39d4a5e6bfbdd2b7?type=hd"></iframe>"#;
        assert_eq!(embed_in_page(page).as_deref(), Some("https://videos.sproutvideo.com/embed/799cd8b11c10efc1f0/39d4a5e6bfbdd2b7?type=hd"));
        let f = download_formats(&json!({"downloads":{"sd":"https://d/sd.mp4","hd":false,"source":"https://d/src.mp4"}}));
        assert_eq!(f.len(), 2);
        assert!(f.iter().any(|f| f.format_id == "source" && f.preference == Some(3)));
    }
}
