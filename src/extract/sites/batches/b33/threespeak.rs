//! 3Speak, video on the Hive blockchain: a video (`3speak.tv/watch?v=<owner>/<permlink>`) and a user's videos
//! (`3speak.tv/user/<name>`). yt-dlp read a JSON blob from the old server-rendered page; today's site is a web app
//! whose player asks `play.3speak.tv/api/watch` for the video (title, HLS link, duration, tags), and whose creator
//! pages list videos from `checker.3speak.tv/api/my-videos`. dx reads those.

use super::common::cap;
use crate::extract::util::{jnum, jstr};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;

#[derive(Debug, PartialEq)]
enum Kind {
    /// (owner, permlink).
    Watch(String, String),
    User(String),
}

fn kind(url: &str) -> Option<Kind> {
    if let Some(c) = crate::extract::util::regex_cached(r"^https?://(?:www\.)?3speak\.tv/watch\?v=([^/&#]+)/([^/$&#?]+)").ok()?.captures(url) {
        return Some(Kind::Watch(c[1].to_string(), c[2].to_string()));
    }
    cap(r"^https?://(?:www\.)?3speak\.tv/user/([^/$&?#]+)", url, "").map(Kind::User)
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn media_from(d: &Value, owner: &str, permlink: &str) -> Media {
    let mut formats = Vec::new();
    for k in ["videoUrl", "videoUrlFallback1", "videoUrlFallback2", "videoUrlFallback3"] {
        if let Some(u) = jstr(d, &[k]).filter(|u| u.starts_with("http")) {
            if !formats.iter().any(|f: &Format| f.url == u) {
                formats.push(Format::hls(if formats.is_empty() { "hls" } else { "hls-fallback" }, &u));
            }
        }
    }
    Media {
        id: permlink.to_string(),
        title: jstr(d, &["title"]).unwrap_or_else(|| permlink.to_string()),
        extractor: "ThreeSpeak".into(),
        webpage_url: format!("https://3speak.tv/watch?v={owner}/{permlink}"),
        uploader: jstr(d, &["owner"]).or_else(|| Some(owner.to_string())),
        description: jstr(d, &["description"]),
        duration: jnum(d, &["duration"]),
        view_count: jnum(d, &["views"]).map(|n| n as u64),
        tags: d["tags"].as_array().map(|a| a.iter().filter_map(|t| t.as_str().map(str::to_string)).collect()).unwrap_or_default(),
        thumbnail: jstr(d, &["thumbnail"]).filter(|t| t.starts_with("http")),
        formats,
        ..Default::default()
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Watch(owner, permlink) => {
            let api = format!("https://play.3speak.tv/api/watch?v={owner}/{permlink}");
            let (status, d) = http.get_json_status(&api, &[("Referer", "https://3speak.tv/")]).await?;
            if status == 404 || d["success"].as_bool() == Some(false) {
                return Err(ExtractError::unavailable(format!("3Speak: {}", jstr(&d, &["error"]).unwrap_or_else(|| "no such video".into()))));
            }
            let m = media_from(&d, &owner, &permlink);
            if m.formats.is_empty() {
                return Err(ExtractError::unavailable("3Speak: no stream for this video"));
            }
            Ok(Extracted::Video(m))
        }
        Kind::User(name) => {
            let mut entries = Vec::new();
            let mut offset = 0u64;
            loop {
                let d = http.get_json(&format!("https://checker.3speak.tv/api/my-videos?username={name}&offset={offset}&limit=50"), &[]).await?;
                let videos = d["data"]["videos"].as_array().cloned().unwrap_or_default();
                for v in &videos {
                    let (Some(owner), Some(id)) = (jstr(v, &["owner"]), jstr(v, &["video_id"]).or_else(|| jstr(v, &["permlink"]))) else { continue };
                    entries.push(Entry { url: format!("https://3speak.tv/watch?v={owner}/{id}"), id: Some(id), title: jstr(v, &["title"]), duration: jnum(v, &["duration"]), uploader: Some(owner) });
                }
                offset += videos.len() as u64;
                let total = jnum(&d, &["data", "total"]).unwrap_or(0.0) as u64;
                if videos.is_empty() || offset >= total || offset > 20_000 {
                    break;
                }
            }
            Ok(Extracted::Playlist(Playlist {
                id: name.clone(),
                title: name.clone(),
                extractor: "ThreeSpeakUser".into(),
                webpage_url: format!("https://3speak.tv/user/{name}"),
                uploader: Some(name),
                entries,
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls() {
        assert_eq!(kind("https://3speak.tv/watch?v=dannyshine/wjgoxyfy"), Some(Kind::Watch("dannyshine".into(), "wjgoxyfy".into())));
        assert_eq!(kind("https://3speak.tv/user/theycallmedan"), Some(Kind::User("theycallmedan".into())));
        assert!(!matches("https://3speak.tv/trending"));
    }

    #[test]
    fn watch() {
        let d = json!({"success": true, "owner": "theycallmedan", "title": "T", "videoUrl": "https://play.3speak.tv/hls?u=x", "videoUrlFallback1": "https://play.3speak.tv/hls?u=x",
            "videoUrlFallback2": "https://play.3speak.tv/hls?u=y", "duration": 12.5, "views": 3, "tags": ["a"], "thumbnail": "x.png"});
        let m = media_from(&d, "theycallmedan", "j04hkb5g");
        assert_eq!(m.formats.len(), 2);
        assert_eq!(m.title, "T");
        assert_eq!(m.thumbnail, None);
    }
}
