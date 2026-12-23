//! StoryFire: a video (`storyfire.com/video-details/<id>`), a user's videos (`storyfire.com/user/<id>/video`) and a
//! series (`storyfire.com/write/series/stories/<id>`), from the site's app API. Every video plays from Vimeo, handed
//! to dx's Vimeo extractor with StoryFire as Referer.

use super::common::{re, search};
use crate::extract::util::{jnum, jstr, smuggle_referer};
use crate::extract::{Entry, ExtractError, Extracted, Http, Playlist, Result};
use serde_json::Value;
use std::sync::OnceLock;

const PAGE_SIZE: usize = 20;
const MAX_PAGES: usize = 500;

#[derive(Debug, PartialEq)]
enum Kind {
    Video(String),
    User(String),
    Series(String),
}

fn kind(url: &str) -> Option<Kind> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(
        &RE,
        r"^https?://(?:www\.)?storyfire\.com/(?:video-details/([0-9a-f]{24})|user/([^/]+)/video|write/series/stories/([^/?&#]+))",
    )
    .captures(url)?;
    if let Some(m) = c.get(1) {
        Some(Kind::Video(m.as_str().into()))
    } else if let Some(m) = c.get(2) {
        Some(Kind::User(m.as_str().into()))
    } else {
        c.get(3).map(|m| Kind::Series(m.as_str().into()))
    }
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// The Vimeo player link of a StoryFire video, with StoryFire as Referer.
fn vimeo_link(video: &Value) -> Option<(String, String)> {
    let id = search(&jstr(video, &["vimeoVideoURL"])?, &[r"https?://player\.vimeo\.com/external/(\d+)"])?;
    Some((id.clone(), smuggle_referer(&format!("https://player.vimeo.com/video/{id}"), "https://storyfire.com/")))
}

fn entry(video: &Value) -> Option<Entry> {
    let (id, url) = vimeo_link(video)?;
    Some(Entry { url, id: Some(id), title: jstr(video, &["title"]), duration: jnum(video, &["videoDuration"]), uploader: jstr(video, &["username"]) })
}

async fn api(http: &Http, path: &str, id: &str, query: &str) -> Result<Value> {
    http.get_json(&format!("https://storyfire.com/app/{path}/{id}{query}"), &[]).await
}

fn series_entries(stories: &Value) -> Vec<Entry> {
    stories.as_object().into_iter().flat_map(|o| o.values()).filter(|s| s["hasVideo"].as_bool() == Some(true)).filter_map(entry).collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let playlist = |id: String, entries: Vec<Entry>| {
        Extracted::Playlist(Playlist { title: id.clone(), id, extractor: "StoryFire".into(), webpage_url: url.to_string(), uploader: None, entries })
    };
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Video(id) => {
            let d = api(http, "generic/video-detail", &id, "").await?;
            let (_, link) = vimeo_link(&d["video"]).ok_or_else(|| ExtractError::unavailable("StoryFire: video not found"))?;
            Ok(Extracted::Url { url: link })
        }
        Kind::User(id) => {
            let mut entries = Vec::new();
            for page in 0..MAX_PAGES {
                let d = api(http, "publicVideos", &id, &format!("?skip={}", page * PAGE_SIZE)).await?;
                let videos = d["videos"].as_array().cloned().unwrap_or_default();
                entries.extend(videos.iter().filter_map(entry));
                if videos.len() < PAGE_SIZE {
                    break;
                }
            }
            Ok(playlist(id, entries))
        }
        Kind::Series(id) => {
            let d = api(http, "seriesStories", &id, "").await?;
            Ok(playlist(id, series_entries(&d)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls_and_parse() {
        assert_eq!(kind("https://storyfire.com/video-details/5df1d132b6378700117f9181"), Some(Kind::Video("5df1d132b6378700117f9181".into())));
        assert_eq!(kind("https://storyfire.com/user/UQ986nFxmAWIgnkZQ0ftVhq4nOk2/video"), Some(Kind::User("UQ986nFxmAWIgnkZQ0ftVhq4nOk2".into())));
        assert_eq!(kind("https://storyfire.com/write/series/stories/-Lq6MsuIHLODO6d2dDkr/"), Some(Kind::Series("-Lq6MsuIHLODO6d2dDkr".into())));
        assert!(!matches("https://storyfire.com/user/x"));
        let s = json!({"a": {"hasVideo": true, "title": "T", "vimeoVideoURL": "https://player.vimeo.com/external/378954662.hd.mp4?s=x"},
            "b": {"hasVideo": false}});
        let e = series_entries(&s);
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].id.as_deref(), Some("378954662"));
        assert!(e[0].url.starts_with("https://player.vimeo.com/video/378954662#dx-referer="));
    }
}
