//! Parti (yt-dlp's PartiVideo, PartiLivestream):
//! - a recording (`parti.com/video/<id>`): `get_livestream_channel_info/recent/<id>` names its HLS recording;
//! - a creator (`parti.com/<creator>`): the creator's user id, then the channel info, which has the live HLS playback
//!   link while the creator is live.
//!
//! The API (`prod-api.parti.com`) sits behind a Cloudflare bot check for clients that are not browsers, which dx
//! answers BLOCKED.

use super::common::{json, re};
use crate::extract::util::{date_from_unix, jnum, jstr, unix_from_iso, url_join};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;
use std::sync::OnceLock;

const SITE: &str = "Parti";

enum Page {
    Video(String),
    Live(String),
}

fn page(url: &str) -> Option<Page> {
    static VIDEO: OnceLock<regex::Regex> = OnceLock::new();
    static LIVE: OnceLock<regex::Regex> = OnceLock::new();
    if let Some(c) = re(&VIDEO, r"^https?://(?:www\.)?parti\.com/video/(\d+)").captures(url) {
        return Some(Page::Video(c[1].to_string()));
    }
    let c = re(&LIVE, r"^https?://(?:www\.)?parti\.com/([\w/-]+)").captures(url)?;
    let slug = c[1].trim_end_matches('/').to_string();
    (!slug.starts_with("video/") && slug != "video" && !slug.is_empty()).then_some(Page::Live(slug))
}

pub fn matches(url: &str) -> bool {
    page(url).is_some()
}

async fn call(http: &Http, path: &str) -> Result<Value> {
    json(http, &format!("https://prod-api.parti.com/parti_v2/profile/{path}"), SITE, &[("Origin", "https://parti.com"), ("Referer", "https://parti.com/")]).await
}

fn recording(id: &str, url: &str, d: &Value) -> Option<Media> {
    let rec = jstr(d, &["livestream_recording"])?;
    let ts = jnum(d, &["event_start_ts"]).map(|n| n as i64);
    Some(Media {
        id: id.to_string(),
        title: jstr(d, &["event_title"]).unwrap_or_else(|| id.to_string()),
        extractor: "parti:video".into(),
        webpage_url: url.to_string(),
        channel: jstr(d, &["user_name"]),
        thumbnail: jstr(d, &["event_file"]).filter(|u| u.starts_with("http")),
        tags: jstr(d, &["category_name"]).into_iter().collect(),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        formats: vec![Format::hls("hls", &url_join("https://media.parti.com/", &rec))],
        ..Default::default()
    })
}

fn live(slug: &str, url: &str, info: &Value) -> Result<Media> {
    if info["channel"]["is_live"].as_bool() != Some(true) {
        return Err(ExtractError::unavailable(format!("{SITE}: {slug} is not live")));
    }
    let playback = jstr(info, &["channel", "playback_url"]).ok_or_else(|| ExtractError::unavailable(format!("{SITE}: no live stream")))?;
    let ev = &info["livestream_event_info"];
    let ts = jstr(info, &["stream", "start_time"]).and_then(|t| unix_from_iso(&t));
    Ok(Media {
        id: slug.to_string(),
        title: jstr(ev, &["event_name"]).unwrap_or_else(|| slug.to_string()),
        extractor: "parti:livestream".into(),
        webpage_url: url.to_string(),
        description: jstr(ev, &["event_description"]),
        thumbnail: jstr(ev, &["livestream_preview_file"]).filter(|u| u.starts_with("http")),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        view_count: jnum(info, &["stream", "viewer_count"]).map(|n| n as u64),
        is_live: Some(true),
        formats: vec![Format::hls("hls", &playback)],
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match page(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Page::Video(id) => {
            let d = call(http, &format!("get_livestream_channel_info/recent/{id}")).await?;
            Ok(Extracted::Video(recording(&id, url, &d).ok_or_else(|| ExtractError::unavailable(format!("{SITE}: no recording for this video")))?))
        }
        Page::Live(slug) => {
            let user = call(http, &format!("user_id_from_name/{}", slug.replace('/', "%23"))).await?;
            let uid = jstr(&user, &["user_id"]).ok_or_else(|| ExtractError::unavailable(format!("{SITE}: no such creator")))?;
            let info = call(http, &format!("get_livestream_channel_info/{uid}")).await?;
            Ok(Extracted::Video(live(&slug, url, &info["channel_info"])?))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_answers() {
        assert!(matches!(page("https://parti.com/video/66284"), Some(Page::Video(v)) if v == "66284"));
        assert!(matches!(page("https://parti.com/247CryptoTracker"), Some(Page::Live(s)) if s == "247CryptoTracker"));
        assert!(page("https://parti.com/").is_none());
        let d = serde_json::json!({"livestream_recording":"recordings/66284/master.m3u8","event_title":"NOW LIVE ","user_name":"ItZTMGG","category_name":"Gaming","event_start_ts":1743044379});
        let m = recording("66284", "u", &d).unwrap();
        assert_eq!(m.formats[0].url, "https://media.parti.com/recordings/66284/master.m3u8");
        assert_eq!((m.upload_date.as_deref(), m.tags.clone()), (Some("20250327"), vec!["Gaming".to_string()]));
        let off = serde_json::json!({"channel":{"is_live":false}});
        assert_eq!(live("x", "u", &off).unwrap_err().code, "VIDEO_UNAVAILABLE");
        let on = serde_json::json!({"channel":{"is_live":true,"playback_url":"https://p/live.m3u8"},"livestream_event_info":{"event_name":"I'm Live"}});
        let m = live("x", "u", &on).unwrap();
        assert_eq!((m.title.as_str(), m.is_live), ("I'm Live", Some(true)));
    }
}
