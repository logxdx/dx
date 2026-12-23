//! GronkhTV (yt-dlp's Gronkh, GronkhFeed, GronkhVods). Since 2026 the site runs on `backend.gronkh.tv/v3` (the v1
//! `api.gronkh.tv` that yt-dlp calls is gone):
//! - a stream (`gronkh.tv/streams/<n>`, `/stream/<n>`, `/watch/stream/<n>`, and the new `/videos/<slug>/<decor>`):
//!   the video document by episode number or slug names the HLS master, chapters, views and date;
//! - the feed (`gronkh.tv`, `gronkh.tv/feed`): the newest videos;
//! - all stream VODs (`gronkh.tv/vods/streams`): the video search, streams only, newest episode first.

use super::common::re;
use crate::extract::util::{date_from_iso, jnum, jstr, unix_from_iso};
use crate::extract::{Chapter, Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::{json, Value};
use std::sync::OnceLock;

const API: &str = "https://backend.gronkh.tv/v3/videos";

enum Page {
    Episode(String),
    Slug(String),
    Feed,
    Vods,
}

fn page(url: &str) -> Option<Page> {
    static EP: OnceLock<regex::Regex> = OnceLock::new();
    static SLUG: OnceLock<regex::Regex> = OnceLock::new();
    static FEED: OnceLock<regex::Regex> = OnceLock::new();
    static VODS: OnceLock<regex::Regex> = OnceLock::new();
    if let Some(c) = re(&EP, r"^https?://(?:www\.)?gronkh\.tv/(?:watch/)?streams?/(\d+)").captures(url) {
        return Some(Page::Episode(c[1].to_string()));
    }
    if let Some(c) = re(&SLUG, r"^https?://(?:www\.)?gronkh\.tv/videos/([A-Za-z0-9]+)(?:[/?#]|$)").captures(url) {
        return Some(Page::Slug(c[1].to_string()));
    }
    if re(&FEED, r"^https?://(?:www\.)?gronkh\.tv(?:/feed)?/?(?:[#?]|$)").is_match(url) {
        return Some(Page::Feed);
    }
    if re(&VODS, r"^https?://(?:www\.)?gronkh\.tv/vods/streams/?(?:[#?]|$)").is_match(url) {
        return Some(Page::Vods);
    }
    None
}

pub fn matches(url: &str) -> bool {
    page(url).is_some()
}

/// The video's own page on the site.
fn watch_url(v: &Value) -> Option<String> {
    let slug = jstr(v, &["meta", "slug"])?;
    Some(match jstr(v, &["meta", "slug_decor"]) {
        Some(d) => format!("https://gronkh.tv/videos/{slug}/{d}"),
        None => format!("https://gronkh.tv/videos/{slug}"),
    })
}

fn entry(v: &Value) -> Option<Entry> {
    Some(Entry {
        url: watch_url(v)?,
        id: jstr(v, &["meta", "episode"]),
        title: jstr(v, &["title"]),
        duration: jnum(v, &["meta", "duration"]),
        uploader: None,
    })
}

fn chapters(v: &Value) -> Vec<Chapter> {
    let mut out: Vec<Chapter> = v["chapters"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| {
            let start = jnum(c, &["start_offset"])?;
            let end = jnum(c, &["end_offset"]).or_else(|| Some(start + jnum(c, &["duration"])?)).unwrap_or(start);
            let title = jstr(c, &["title"]).or_else(|| jstr(c, &["category", "title"])).unwrap_or_default();
            Some(Chapter { start_time: start, end_time: end, title })
        })
        .collect();
    out.sort_by(|a, b| a.start_time.total_cmp(&b.start_time));
    out
}

fn media(v: &Value, url: &str) -> Result<Media> {
    let playlist = jstr(v, &["urls", "playlist"]).ok_or_else(|| ExtractError::unavailable("GronkhTV: this video has no stream"))?;
    let created = jstr(v, &["created_at"]);
    let id = jstr(v, &["meta", "episode"]).or_else(|| jstr(v, &["id"])).unwrap_or_default();
    Ok(Media {
        title: jstr(v, &["title"]).unwrap_or_else(|| id.clone()),
        id,
        extractor: "gronkh".into(),
        webpage_url: watch_url(v).unwrap_or_else(|| url.to_string()),
        description: jstr(v, &["description"]),
        view_count: jnum(v, &["views"]).map(|n| n as u64),
        thumbnail: jstr(v, &["urls", "thumbnail"]),
        duration: jnum(v, &["meta", "duration"]),
        upload_date: created.as_deref().and_then(date_from_iso),
        timestamp: created.as_deref().and_then(unix_from_iso),
        tags: v["tags"].as_array().map(|a| a.iter().filter_map(|t| jstr(t, &["title"])).collect()).unwrap_or_default(),
        chapters: chapters(v),
        formats: vec![Format::hls("hls", &playlist)],
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let hdr = [("Accept", "application/json"), ("Referer", "https://gronkh.tv/")];
    match page(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Page::Episode(n) => {
            let v = http.get_json(&format!("{API}/episode/{n}"), &hdr).await?;
            Ok(Extracted::Video(media(&v["data"], url)?))
        }
        Page::Slug(s) => {
            let v = http.get_json(&format!("{API}/slug/{s}"), &hdr).await?;
            Ok(Extracted::Video(media(&v["data"], url)?))
        }
        Page::Feed => {
            let v = http.get_json(&format!("{API}/discovery/newest"), &hdr).await?;
            let entries = v["data"].as_array().into_iter().flatten().filter_map(entry).collect();
            Ok(Extracted::Playlist(Playlist {
                id: "feed".into(),
                title: "feed".into(),
                extractor: "gronkh:feed".into(),
                webpage_url: url.to_string(),
                uploader: None,
                entries,
            }))
        }
        Page::Vods => {
            let mut entries: Vec<Entry> = Vec::new();
            for p in 1..=200u32 {
                let body = json!({"order": "episode", "dir": "desc", "type": "stream", "page": p});
                // No Referer: from the site's own origin the backend expects its SPA's CSRF cookie (HTTP 419).
                let v = http.post_json(&format!("{API}/search"), &body, &[("Accept", "application/json")]).await?;
                let items = v["data"].as_array().cloned().unwrap_or_default();
                entries.extend(items.iter().filter(|i| jstr(i, &["meta", "type"]).as_deref() == Some("stream")).filter_map(entry));
                let last = jnum(&v, &["meta", "last_page"]).unwrap_or(0.0) as u32;
                if items.is_empty() || p >= last {
                    break;
                }
            }
            Ok(Extracted::Playlist(Playlist {
                id: "vods".into(),
                title: "vods".into(),
                extractor: "gronkh:vods".into(),
                webpage_url: url.to_string(),
                uploader: None,
                entries,
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert!(matches!(page("https://gronkh.tv/streams/657"), Some(Page::Episode(n)) if n == "657"));
        assert!(matches!(page("https://gronkh.tv/stream/536"), Some(Page::Episode(n)) if n == "536"));
        assert!(matches!(page("https://gronkh.tv/watch/stream/546"), Some(Page::Episode(n)) if n == "546"));
        assert!(matches!(page("https://gronkh.tv/videos/4b1u0r3/stream-657"), Some(Page::Slug(s)) if s == "4b1u0r3"));
        assert!(matches!(page("https://gronkh.tv/feed"), Some(Page::Feed)));
        assert!(matches!(page("https://gronkh.tv"), Some(Page::Feed)));
        assert!(matches!(page("https://gronkh.tv/vods/streams"), Some(Page::Vods)));
        assert!(page("https://gronkh.tv/imprint").is_none());
    }

    #[test]
    fn video_document() {
        let v = json!({"id":"019e","title":"H.O.R.D.E.","views":216470,"meta":{"slug":"4b1u0r3","slug_decor":"stream-657","episode":"657","duration":31463},
            "urls":{"playlist":"https://backend.gronkh.tv/v3/videos/019e/playlist","thumbnail":"https://02.cdn.vod.farm/preview/x.jpg"},
            "created_at":"2022-11-11T16:30:07.000000Z",
            "chapters":[{"category":{"title":"Special Events"},"start_offset":1468,"end_offset":5097,"title":null},
                        {"category":{"title":"Just Chatting"},"start_offset":0,"end_offset":1467,"title":null}]});
        let m = media(&v, "https://gronkh.tv/streams/657").unwrap();
        assert_eq!(m.id, "657");
        assert_eq!(m.upload_date.as_deref(), Some("20221111"));
        assert_eq!(m.webpage_url, "https://gronkh.tv/videos/4b1u0r3/stream-657");
        assert_eq!(m.chapters.len(), 2);
        assert_eq!(m.chapters[0].title, "Just Chatting");
        assert_eq!(m.chapters[1].start_time, 1468.0);
    }
}
