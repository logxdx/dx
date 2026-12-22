//! Audius tracks, playlists/albums and artists (`audius.co/<artist>[/<track>|/playlist/<x>|/album/<x>]`) through the
//! public API (`api.audius.co`, which names the discovery node to use). A track streams as MP3.

use crate::extract::util::{date_from_unix, enc, host, jnum, jstr, ju64, path_parts, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Thumbnail};
use serde_json::Value;
use std::sync::{Mutex, OnceLock};

const APP: &str = "dx";
const RESERVED: &[&str] = &[
    "trending", "explore", "feed", "search", "upload", "settings", "signin", "signup", "notifications", "library", "messages",
    "favorites", "history", "dashboard", "rewards", "purchases", "oauth", "app", "legal", "download", "api", "embed", "help",
];

pub fn matches(url: &str) -> bool {
    let p = path_parts(url);
    host(url) == "audius.co" && !p.is_empty() && !RESERVED.contains(&p[0].as_str())
}

async fn api_base(http: &Http) -> String {
    static C: OnceLock<Mutex<Option<String>>> = OnceLock::new();
    let cell = C.get_or_init(|| Mutex::new(None));
    if let Some(b) = cell.lock().unwrap().clone() {
        return b;
    }
    let base = http
        .get_json("https://api.audius.co/", &[])
        .await
        .ok()
        .and_then(|d| d["data"].as_array().and_then(|a| a.first()).and_then(Value::as_str).map(str::to_string))
        .unwrap_or_else(|| "https://api.audius.co".into());
    let base = base.trim_end_matches('/').to_string();
    *cell.lock().unwrap() = Some(base.clone());
    base
}

async fn api(http: &Http, base: &str, path: &str) -> Result<Value> {
    let sep = if path.contains('?') { '&' } else { '?' };
    let (status, d) = http.get_json_status(&format!("{base}/v1{path}{sep}app_name={APP}"), &[]).await?;
    if status == 404 {
        return Err(ExtractError::unavailable("Audius: not found"));
    }
    if status >= 400 {
        return Err(ExtractError::new("HTTP_STATUS", format!("Audius API answered {status}: {}", jstr(&d, &["message"]).unwrap_or_default())));
    }
    Ok(d["data"].clone())
}

fn entry(t: &Value) -> Option<Entry> {
    Some(Entry {
        url: format!("https://audius.co{}", jstr(t, &["permalink"])?),
        id: jstr(t, &["id"]),
        title: jstr(t, &["title"]),
        duration: jnum(t, &["duration"]),
        uploader: jstr(t, &["user", "name"]),
    })
}

fn track(base: &str, d: &Value) -> Result<Media> {
    let id = jstr(d, &["id"]).ok_or_else(|| ExtractError::parse("Audius track without an id"))?;
    if d["is_stream_gated"].as_bool() == Some(true) {
        return Err(ExtractError::login("Audius: this track is gated (purchase or follow required)"));
    }
    let f = Format::http("mp3", &format!("{base}/v1/tracks/{id}/stream?app_name={APP}"), "mp3").audio_only("mp3");
    let ts = jstr(d, &["release_date"]).or_else(|| jstr(d, &["created_at"])).and_then(|t| unix_from_iso(&t));
    let mut thumbs: Vec<Thumbnail> = ["150x150", "480x480", "1000x1000"]
        .iter()
        .filter_map(|k| {
            let w = k.split('x').next()?.parse().ok();
            Some(Thumbnail { url: jstr(d, &["artwork", k])?, width: w, height: w })
        })
        .collect();
    thumbs.dedup_by(|a, b| a.url == b.url);
    let permalink = jstr(d, &["permalink"]).map(|p| format!("https://audius.co{p}")).unwrap_or_default();
    Ok(Media {
        id,
        title: jstr(d, &["title"]).unwrap_or_else(|| "track".into()),
        extractor: "audius".into(),
        webpage_url: permalink,
        uploader: jstr(d, &["user", "name"]),
        uploader_id: jstr(d, &["user", "handle"]),
        duration: jnum(d, &["duration"]),
        description: jstr(d, &["description"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        view_count: ju64(d, &["play_count"]),
        like_count: ju64(d, &["favorite_count"]),
        tags: jstr(d, &["genre"]).into_iter().chain(jstr(d, &["tags"]).into_iter().flat_map(|t| t.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect::<Vec<_>>())).collect(),
        thumbnail: thumbs.last().map(|t| t.url.clone()),
        thumbnails: thumbs,
        formats: vec![f],
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let base = api_base(http).await;
    let page = url.split(['?', '#']).next().unwrap_or(url).trim_end_matches('/');
    let d = api(http, &base, &format!("/resolve?url={}", enc(page))).await?;
    let d = match d {
        Value::Array(a) => a.into_iter().next().unwrap_or(Value::Null),
        d => d,
    };
    if d.get("playlist_name").is_some() {
        let id = jstr(&d, &["id"]).unwrap_or_default();
        let tracks = api(http, &base, &format!("/playlists/{id}/tracks")).await?;
        let is_album = d["is_album"].as_bool() == Some(true);
        return Ok(Extracted::Playlist(Playlist {
            id,
            title: jstr(&d, &["playlist_name"]).unwrap_or_default(),
            extractor: if is_album { "audius:album" } else { "audius:playlist" }.into(),
            webpage_url: page.to_string(),
            uploader: jstr(&d, &["user", "name"]),
            entries: tracks.as_array().into_iter().flatten().filter_map(entry).collect(),
        }));
    }
    if d.get("handle").is_some() && d.get("title").is_none() {
        let id = jstr(&d, &["id"]).unwrap_or_default();
        let mut entries = Vec::new();
        for page_no in 0..50 {
            let batch = api(http, &base, &format!("/users/{id}/tracks?limit=100&offset={}", page_no * 100)).await?;
            let a = batch.as_array().cloned().unwrap_or_default();
            entries.extend(a.iter().filter_map(entry));
            if a.len() < 100 {
                break;
            }
        }
        return Ok(Extracted::Playlist(Playlist {
            id,
            title: jstr(&d, &["name"]).or_else(|| jstr(&d, &["handle"])).unwrap_or_default(),
            extractor: "audius:artist".into(),
            webpage_url: page.to_string(),
            uploader: jstr(&d, &["name"]),
            entries,
        }));
    }
    if d.get("title").is_some() {
        return Ok(Extracted::Video(track(&base, &d)?));
    }
    Err(ExtractError::unsupported(url))
}

#[cfg(test)]
mod tests {
    #[test]
    fn links() {
        assert!(super::matches("https://audius.co/voltra/radar-103692"));
        assert!(super::matches("https://audius.co/pzl/"));
        assert!(super::matches("https://audius.co/test_acc/playlist/test-playlist-22910"));
        assert!(!super::matches("https://audius.co/trending"));
        assert!(!super::matches("https://audius.co/"));
    }
}
