//! Truth Social posts with a video (`truthsocial.com/@<user>[/posts]/<id>`), as yt-dlp's Truth extractor: the
//! Mastodon-style statuses API gives the post and its video attachment. Truth Social serves its videos through
//! Rumble (the attachment's `external_video_id`), whose embed API gives the MP4/WebM renditions; the attachment's own
//! file sits behind a Cloudflare check and is the fallback only.

use super::common::{clean_html, media};
use crate::extract::util::{date_from_unix, host, jnum, jstr, ju64, path_parts, title_from_text, unix_from_iso, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Result};
use serde_json::Value;

fn status_id(url: &str) -> Option<String> {
    if host(url) != "truthsocial.com" {
        return None;
    }
    let p = path_parts(url);
    let id = match p.as_slice() {
        [u, posts, id] if u.starts_with('@') && posts == "posts" => id,
        [u, id] if u.starts_with('@') => id,
        _ => return None,
    };
    (!id.is_empty() && id.chars().all(|c| c.is_ascii_digit())).then(|| id.clone())
}

pub fn matches(url: &str) -> bool {
    status_id(url).is_some()
}

/// Formats of a Rumble embed (`ua`: {"mp4": {"480": {url, meta}}, "webm": ..., "hls": ...}).
fn rumble_formats(v: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    for (kind, by_q) in v["ua"].as_object().into_iter().flatten() {
        for (q, f) in by_q.as_object().into_iter().flatten() {
            let Some(u) = jstr(f, &["url"]) else { continue };
            let mut fm = if kind == "hls" || u.contains(".m3u8") {
                Format::hls(&format!("hls-{q}"), &u)
            } else if kind == "mp4" || kind == "webm" {
                Format::http(&format!("{kind}-{q}"), &u, kind)
            } else {
                continue;
            };
            fm.width = ju64(f, &["meta", "w"]).map(|x| x as u32);
            fm.height = ju64(f, &["meta", "h"]).map(|x| x as u32).or_else(|| q.parse().ok());
            fm.tbr = jnum(f, &["meta", "bitrate"]);
            fm.filesize = ju64(f, &["meta", "size"]);
            out.push(fm);
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = status_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let s = http.get_json(&format!("https://truthsocial.com/api/v1/statuses/{id}"), &[("Accept", "application/json")]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("Truth Social: no such post"),
        "HTTP_FORBIDDEN" => ExtractError::login("Truth Social: this post is not public"),
        _ => e,
    })?;
    let att = s["media_attachments"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|m| matches!(jstr(m, &["type"]).as_deref(), Some("video" | "gifv")))
        .ok_or_else(|| ExtractError::unavailable("Truth Social: this post has no video"))?;
    let mut formats = Vec::new();
    if let Some(rid) = jstr(att, &["external_video_id"]) {
        if let Ok(r) = http.get_json(&format!("https://rumble.com/embedJS/u3/?request=video&ver=2&v={rid}"), &[]).await {
            formats = rumble_formats(&r);
        }
    }
    if formats.is_empty() {
        let u = jstr(att, &["url"]).ok_or_else(|| ExtractError::unavailable("Truth Social gave no video link"))?;
        // The file host answers a non-browser client with a Cloudflare check.
        if let Err(e) = http.probe(&u, &[("Referer", "https://truthsocial.com/")]).await {
            if e.code == "BLOCKED" {
                return Err(ExtractError::blocked("Truth Social's video host (and Rumble, which serves its videos)"));
            }
        }
        let ext = match url_ext(&u).as_deref() {
            Some("qt" | "mov") => "mov".to_string(),
            Some(e) => e.to_string(),
            None => "mp4".into(),
        };
        let mut f = Format::http("original", &u, &ext);
        f.width = ju64(att, &["meta", "original", "width"]).map(|x| x as u32);
        f.height = ju64(att, &["meta", "original", "height"]).map(|x| x as u32);
        formats.push(f);
    }
    let user = jstr(&s, &["account", "username"]).map(|u| u.trim().to_string());
    let text = jstr(&s, &["content"]).map(|c| clean_html(&c)).unwrap_or_default();
    let title = title_from_text(&text, 80).unwrap_or_else(|| format!("Truth by @{}", user.clone().unwrap_or_default()));
    let page = jstr(&s, &["url"]).unwrap_or_else(|| url.to_string());
    let mut m = media("truth", &id, &title, &page);
    m.description = (!text.is_empty()).then_some(text);
    m.formats = formats;
    m.timestamp = jstr(&s, &["created_at"]).and_then(|t| unix_from_iso(&t));
    m.upload_date = m.timestamp.map(date_from_unix);
    m.uploader = jstr(&s, &["account", "display_name"]).map(|u| u.trim().to_string());
    m.uploader_id = user;
    m.like_count = ju64(&s, &["favourites_count"]);
    m.duration = jnum(att, &["meta", "original", "duration"]);
    m.thumbnail = jstr(att, &["preview_url"]);
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids() {
        assert_eq!(status_id("https://truthsocial.com/@realDonaldTrump/posts/108779000807761862").as_deref(), Some("108779000807761862"));
        assert_eq!(status_id("https://truthsocial.com/@realDonaldTrump/108779000807761862").as_deref(), Some("108779000807761862"));
        assert_eq!(status_id("https://truthsocial.com/@realDonaldTrump"), None);
        assert_eq!(status_id("https://truthsocial.com/@realDonaldTrump/media"), None);
    }

    #[test]
    fn rumble() {
        let v = serde_json::json!({"ua": {"mp4": {"480": {"url": "https://r/a.mp4", "meta": {"bitrate": 819, "size": 3, "w": 854, "h": 462}}},
            "webm": {"480": {"url": "https://r/a.webm", "meta": {}}}}});
        let f = rumble_formats(&v);
        assert_eq!(f.len(), 2);
        assert_eq!(f.iter().find(|f| f.ext == "webm").unwrap().height, Some(480));
    }
}
