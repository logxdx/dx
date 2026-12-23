//! BitChute through its web API: a video (`bitchute.com/video/<id>`, `/embed/<id>`, `/torrent/<x>/<id>.webtorrent`,
//! `old.bitchute.com/...`) with its MP4 (or a live HLS) and metadata, and a channel's or playlist's videos
//! (`bitchute.com/channel/<id or slug>`, `/playlist/<id>`). A file a seed server no longer has is looked for on the
//! other seed servers, as yt-dlp does.

use crate::extract::util::{date_from_unix, host, jstr, ju64, parse_duration, path_parts, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::{json, Value};

const API: &str = "https://api.bitchute.com/api/beta";
const SEEDS: [&str; 16] = [
    "seed122", "seed125", "seed126", "seed128", "seed132", "seed150", "seed151", "seed152", "seed153", "seed167", "seed171", "seed177",
    "seed305", "seed307", "seedp29xb", "zb10-7gsop1v78",
];

#[derive(Debug, PartialEq)]
enum Kind {
    Video(String),
    Channel(String),
    Playlist(String),
}

fn kind(url: &str) -> Option<Kind> {
    if !matches!(host(url).as_str(), "bitchute.com" | "old.bitchute.com") {
        return None;
    }
    let ok = |id: &str| !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    let p = path_parts(url);
    let p: Vec<&str> = p.iter().map(String::as_str).collect();
    match p.as_slice() {
        ["video" | "embed", id, ..] if id.len() >= 6 && ok(id) => Some(Kind::Video(id.to_string())),
        ["torrent", _, file] => {
            let id = file.strip_suffix(".webtorrent").unwrap_or(file);
            (id.len() >= 6 && ok(id)).then(|| Kind::Video(id.to_string()))
        }
        ["channel", id, ..] if ok(id) => Some(Kind::Channel(id.to_string())),
        ["playlist", id, ..] if ok(id) => Some(Kind::Playlist(id.to_string())),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

#[cfg(test)]
fn video_id(url: &str) -> Option<String> {
    match kind(url)? {
        Kind::Video(id) => Some(id),
        _ => None,
    }
}

/// The same file on BitChute's other seed servers (`https://seed123.bitchute.com/...`).
fn seed_alternatives(u: &str) -> Vec<String> {
    let Some((scheme, rest)) = u.split_once("://") else { return Vec::new() };
    let Some((h, tail)) = rest.split_once(".bitchute.com") else { return Vec::new() };
    if !(h.starts_with("seed") && h[4..].chars().all(|c| c.is_ascii_digit()) && h.len() > 4) {
        return Vec::new();
    }
    SEEDS.iter().filter(|s| **s != h).map(|s| format!("{scheme}://{s}.bitchute.com{tail}")).collect()
}

async fn api(http: &Http, ep: &str, body: Value) -> Result<Value> {
    http.post_json(&format!("{API}/{ep}"), &body, &[("Accept", "application/json")]).await
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Video(id) => video(http, &id).await,
        Kind::Channel(c) => {
            let ch = api(http, "channel", json!({"channel_id": c})).await.map_err(|e| match e.code {
                "NOT_FOUND" => ExtractError::unavailable("BitChute: no such channel"),
                _ => e,
            })?;
            let cid = jstr(&ch, &["channel_id"]).unwrap_or(c.clone());
            let entries = list(http, "channel/videos", json!({"channel_id": cid}), |v| v.clone()).await?;
            Ok(Extracted::Playlist(Playlist {
                id: c.clone(),
                title: jstr(&ch, &["channel_name"]).unwrap_or(c.clone()),
                extractor: "BitChuteChannel".into(),
                webpage_url: format!("https://www.bitchute.com/channel/{}/", jstr(&ch, &["url_slug"]).unwrap_or(c)),
                uploader: jstr(&ch, &["profile_name"]),
                entries,
            }))
        }
        Kind::Playlist(p) => {
            let pl = api(http, "playlist", json!({"playlist_id": p})).await.map_err(|e| match e.code {
                "NOT_FOUND" => ExtractError::unavailable("BitChute: no such playlist"),
                _ => e,
            })?;
            let entries = list(http, "playlist/videos", json!({"playlist_id": p}), |v| v["video"].clone()).await?;
            Ok(Extracted::Playlist(Playlist {
                id: p.clone(),
                title: jstr(&pl, &["playlist_name"]).unwrap_or(p.clone()),
                extractor: "BitChuteChannel".into(),
                webpage_url: format!("https://www.bitchute.com/playlist/{p}/"),
                uploader: jstr(&pl, &["channel", "channel_name"]),
                entries,
            }))
        }
    }
}

/// A channel's or playlist's videos, 50 at a time.
async fn list(http: &Http, ep: &str, base: Value, video_of: impl Fn(&Value) -> Value) -> Result<Vec<Entry>> {
    let mut out = Vec::new();
    for page in 0..200 {
        let mut body = base.clone();
        body["offset"] = json!(page * 50);
        body["limit"] = json!(50);
        let d = api(http, ep, body).await?;
        let rows = d["videos"].as_array().cloned().unwrap_or_default();
        if rows.is_empty() {
            break;
        }
        for r in &rows {
            let v = video_of(r);
            let Some(id) = jstr(&v, &["video_id"]) else { continue };
            out.push(Entry {
                url: format!("https://www.bitchute.com/video/{id}/"),
                id: Some(id),
                title: jstr(&v, &["video_name"]),
                duration: jstr(&v, &["duration"]).and_then(|d| parse_duration(&d)),
                uploader: None,
            });
        }
    }
    Ok(out)
}

async fn video(http: &Http, id: &str) -> Result<Extracted> {
    let body = json!({"video_id": id});
    let media = api(http, "video/media", body.clone()).await.map_err(|e| match e.code {
        "HTTP_FORBIDDEN" => ExtractError::new("GEO_BLOCKED", "BitChute: this video is blocked in your country (try --proxy)"),
        "NOT_FOUND" => ExtractError::unavailable("BitChute: video not found or removed"),
        _ => e,
    })?;
    let src = jstr(&media, &["media_url"]).ok_or_else(|| ExtractError::unavailable("BitChute gave no video link"))?;
    let f = if src.contains(".m3u8") {
        Format::hls("hls", &src)
    } else {
        // The first seed server that has the file (a link on another host is taken as given).
        let alts = seed_alternatives(&src);
        let mut found = alts.is_empty().then(|| (src.clone(), None));
        for u in std::iter::once(src.clone()).chain(alts) {
            if let Ok((_, _, size)) = http.probe(&u, &[]).await {
                found = Some((u, size));
                break;
            }
        }
        let (u, size) = found.ok_or_else(|| ExtractError::unavailable("BitChute: this video's file is on no seed server (is it playable in the browser?)"))?;
        let mut f = Format::http("mp4", &u, "mp4");
        f.filesize = size;
        f
    };
    let v = api(http, "video", body).await.unwrap_or_default();
    let ch = match jstr(&v, &["channel", "channel_id"]) {
        Some(c) => api(http, "channel", json!({"channel_id": c})).await.unwrap_or_default(),
        None => Value::Null,
    };
    let ts = jstr(&v, &["date_published"]).and_then(|t| unix_from_iso(&t));
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title: jstr(&v, &["video_name"]).unwrap_or_else(|| id.to_string()),
        extractor: "bitchute".into(),
        webpage_url: format!("https://www.bitchute.com/video/{id}/"),
        description: jstr(&v, &["description"]),
        uploader: jstr(&ch, &["profile_name"]).or_else(|| jstr(&v, &["channel", "channel_name"])),
        uploader_id: jstr(&ch, &["profile_id"]).or_else(|| jstr(&v, &["profile_id"])),
        channel: jstr(&ch, &["channel_name"]).or_else(|| jstr(&v, &["channel", "channel_name"])),
        channel_id: jstr(&ch, &["channel_id"]).or_else(|| jstr(&v, &["channel", "channel_id"])),
        duration: jstr(&v, &["duration"]).and_then(|d| parse_duration(&d)),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        view_count: ju64(&v, &["view_count"]),
        is_live: jstr(&v, &["state_id"]).map(|s| s == "live"),
        thumbnail: jstr(&v, &["thumbnail_url"]),
        tags: v["hashtags"].as_array().map(|a| a.iter().filter_map(|t| t.as_str().map(str::to_string)).collect()).unwrap_or_default(),
        formats: vec![f],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids() {
        assert_eq!(video_id("https://www.bitchute.com/video/UGlrF9o9b-Q/").as_deref(), Some("UGlrF9o9b-Q"));
        assert_eq!(video_id("https://www.bitchute.com/embed/lbb5G1hjPhw/").as_deref(), Some("lbb5G1hjPhw"));
        assert_eq!(video_id("https://old.bitchute.com/video/UGlrF9o9b-Q/").as_deref(), Some("UGlrF9o9b-Q"));
        assert_eq!(video_id("https://www.bitchute.com/torrent/Zee5BE49045h/szoMrox2JEI.webtorrent").as_deref(), Some("szoMrox2JEI"));
        assert_eq!(video_id("https://www.bitchute.com/channel/bitchute/"), None);
    }

    #[test]
    fn lists() {
        assert_eq!(kind("https://www.bitchute.com/channel/bitchute/"), Some(Kind::Channel("bitchute".into())));
        assert_eq!(kind("https://www.bitchute.com/playlist/wV9Imujxasw9/"), Some(Kind::Playlist("wV9Imujxasw9".into())));
        assert_eq!(kind("https://old.bitchute.com/playlist/wV9Imujxasw9/"), Some(Kind::Playlist("wV9Imujxasw9".into())));
        assert_eq!(kind("https://www.bitchute.com/search?q=x"), None);
    }

    #[test]
    fn seeds() {
        let alts = seed_alternatives("https://seed305.bitchute.com/hU2elaB5u3kB/UGlrF9o9b-Q.mp4");
        assert_eq!(alts.len(), 15);
        assert!(alts.contains(&"https://seed122.bitchute.com/hU2elaB5u3kB/UGlrF9o9b-Q.mp4".to_string()));
        assert!(seed_alternatives("https://cdn.example.com/x.mp4").is_empty());
    }
}
