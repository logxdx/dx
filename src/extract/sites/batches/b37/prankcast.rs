//! PrankCast shows and posts: `prankcast.com/<user>/showreel/<id>-<slug>` and `prankcast.com/<user>/posts/<id>[-<slug>]`.
//! Older pages carried the show or post in their Next.js data (`ssr_data_showreel`, `ssr_data_posts`), as yt-dlp
//! reads them; the current site renders posts in the browser from its public post API
//! (`/api/private/post/select?option=id&id=<n>`, which the web app calls without a session), and a showreel link
//! redirects to its post. Each item is one MP3 recording.

use super::common::{next_data, re};
use crate::extract::util::{date_from_unix, jnum, jstr, meta, path_parts, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;
use std::sync::OnceLock;

#[derive(Debug, PartialEq)]
enum Kind {
    Showreel(String),
    Post(String),
}

fn kind(url: &str) -> Option<Kind> {
    static SHOW: OnceLock<regex::Regex> = OnceLock::new();
    static POST: OnceLock<regex::Regex> = OnceLock::new();
    if let Some(c) = re(&SHOW, r"^https?://(?:www\.)?prankcast\.com/[^/?#]+/showreel/(\d+)-[^/?#]+").captures(url) {
        return Some(Kind::Showreel(c[1].to_string()));
    }
    re(&POST, r"^https?://(?:www\.)?prankcast\.com/[^/?#]+/posts/(\d+)(?:-[^/?#]+)?/?(?:[?#]|$)").captures(url).map(|c| Kind::Post(c[1].to_string()))
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn id_str(v: &Value) -> Option<String> {
    match v {
        Value::Number(n) => Some(n.to_string()),
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        _ => None,
    }
}

fn audio(url: &str) -> Vec<Format> {
    vec![Format::http("mp3", url, "mp3").audio_only("mp3")]
}

/// A show from the old `ssr_data_showreel` page data.
fn showreel_media(id: &str, s: &Value, og_title: Option<String>, url: &str) -> Result<Media> {
    let base = jstr(s, &["broadcast_url"]).ok_or_else(|| ExtractError::unavailable("PrankCast: no recording for this show"))?;
    let hash = jstr(s, &["recording_hash"]).ok_or_else(|| ExtractError::unavailable("PrankCast: no recording for this show"))?;
    let start = jstr(s, &["start_date"]).and_then(|d| unix_from_iso(&d));
    let end = jstr(s, &["end_date"]).and_then(|d| unix_from_iso(&d));
    Ok(Media {
        id: id.to_string(),
        title: jstr(s, &["broadcast_title"]).or(og_title).unwrap_or_else(|| id.to_string()),
        extractor: "PrankCast".into(),
        webpage_url: url.to_string(),
        uploader: jstr(s, &["user_name"]),
        channel_id: id_str(&s["user_id"]),
        timestamp: start,
        upload_date: start.map(date_from_unix),
        duration: start.zip(end).map(|(a, b)| (b - a) as f64),
        description: jstr(s, &["broadcast_description"]),
        tags: jstr(s, &["broadcast_tags"]).map(|t| t.split(',').map(str::to_string).collect()).unwrap_or_default(),
        formats: audio(&format!("{base}{hash}.mp3")),
        ..Default::default()
    })
}

/// A post (from the page data or the post API).
fn post_media(id: &str, post: &Value, og_title: Option<String>, url: &str) -> Result<Media> {
    let contents: Value = jstr(post, &["post_contents_json"]).and_then(|c| serde_json::from_str(&c).ok()).unwrap_or_default();
    let content = &contents[0];
    let file = jstr(content, &["secure_url"])
        .filter(|u| u.starts_with("http"))
        .or_else(|| jstr(content, &["url"]).filter(|u| u.starts_with("http")))
        .ok_or_else(|| ExtractError::unavailable("PrankCast: this post has no recording"))?;
    // `start_date`/`crdate` are UTC times written with a space.
    let timestamp = jstr(content, &["start_date"])
        .or_else(|| jstr(content, &["crdate"]))
        .and_then(|d| unix_from_iso(&d))
        .or_else(|| jstr(content, &["created_at"]).and_then(|d| unix_from_iso(&d)))
        .or_else(|| jnum(post, &["broadcast_start_unix"]).map(|t| t as i64));
    let ext = jstr(content, &["extention"]).filter(|e| matches!(e.as_str(), "mp3" | "m4a" | "wav" | "ogg")).unwrap_or_else(|| "mp3".into());
    Ok(Media {
        id: id.to_string(),
        title: jstr(post, &["post_title"]).filter(|t| !t.is_empty()).or(og_title).unwrap_or_else(|| id.to_string()),
        extractor: "PrankCastPost".into(),
        webpage_url: url.to_string(),
        description: jstr(post, &["post_body"]),
        tags: jstr(post, &["post_tags"])
            .map(|t| t.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect())
            .unwrap_or_default(),
        channel_id: id_str(&post["user_id"]),
        uploader: jstr(post, &["user_name"]),
        timestamp,
        upload_date: timestamp.map(date_from_unix),
        duration: jnum(content, &["duration"]),
        formats: vec![Format::http(&ext, &file, &ext).audio_only(&ext)],
        ..Default::default()
    })
}

async fn post_from_api(http: &Http, post_id: &str) -> Result<Value> {
    let d = http.get_json(&format!("https://prankcast.com/api/private/post/select?option=id&id={post_id}"), &[("Referer", "https://prankcast.com/")]).await?;
    let post = d[0].clone();
    if !post.is_object() {
        return Err(ExtractError::unavailable("PrankCast: post not found"));
    }
    Ok(post)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let k = kind(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (final_url, html) = http.get_text(url, &[]).await?;
    let og = meta(&html, &["og:title"]).map(|t| t.trim_end_matches(" | Prankcast").to_string());
    let props = next_data(&html).map(|d| d["props"]["pageProps"].clone()).unwrap_or_default();
    match k {
        Kind::Showreel(id) => {
            if props["ssr_data_showreel"].is_object() {
                return Ok(Extracted::Video(showreel_media(&id, &props["ssr_data_showreel"], og, url)?));
            }
            // The show now redirects to its post.
            let p = path_parts(&final_url);
            let post_id = match p.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
                [_, "posts", pid, ..] => pid.split('-').next().unwrap_or("").to_string(),
                _ => return Err(ExtractError::unavailable("PrankCast: show not found")),
            };
            let post = post_from_api(http, &post_id).await?;
            let mut m = post_media(&id, &post, og, url)?;
            m.extractor = "PrankCast".into();
            Ok(Extracted::Video(m))
        }
        Kind::Post(id) => {
            let post = match &props["ssr_data_posts"] {
                p @ Value::Object(_) => p.clone(),
                _ => post_from_api(http, &id).await?,
            };
            Ok(Extracted::Video(post_media(&id, &post, og, url)?))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls() {
        assert_eq!(
            kind("https://prankcast.com/Devonanustart/showreel/1561-Beverly-is-back-like-a-heart-attack-"),
            Some(Kind::Showreel("1561".into()))
        );
        assert_eq!(kind("https://prankcast.com/devonanustart/posts/6214-happy-national-rachel-day-"), Some(Kind::Post("6214".into())));
        assert_eq!(kind("https://prankcast.com/devonanustart/posts/6214"), Some(Kind::Post("6214".into())));
        assert!(!matches("https://prankcast.com/devonanustart/posts"));
        assert!(!matches("https://prankcast.com/devonanustart/showreel/1561"));
    }

    #[test]
    fn parse() {
        let post = json!({"post_id": 6214, "user_id": 4, "user_name": "Devonanustart", "post_title": "Happy National Rachel Day!",
            "post_body": "", "post_tags": " a, ,b",
            "post_contents_json": "[{\"url\": \"https://media2.dialtribe.com/x.mp3\", \"duration\": 13175, \"start_date\": \"2024-01-04 02:05:38\", \"extention\": \"mp3\"}]"});
        let m = post_media("6214", &post, None, "u").unwrap();
        assert_eq!(m.timestamp, Some(1704333938));
        assert_eq!(m.upload_date.as_deref(), Some("20240104"));
        assert_eq!((m.duration, m.channel_id.as_deref()), (Some(13175.0), Some("4")));
        assert_eq!(m.tags, vec!["a", "b"]);
        let show = json!({"broadcast_url": "https://r/", "recording_hash": "h", "start_date": "2022-08-25T01:39:35Z",
            "end_date": "2022-08-25T03:51:33Z", "user_id": 4, "broadcast_title": "Beverly", "broadcast_tags": "prank call,prank"});
        let m = showreel_media("1561", &show, None, "u").unwrap();
        assert_eq!(m.formats[0].url, "https://r/h.mp3");
        assert_eq!(m.duration, Some(7918.0));
    }
}
