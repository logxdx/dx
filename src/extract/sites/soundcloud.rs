//! SoundCloud tracks, sets and artists' track lists, through api-v2 with the web app's client id (read from its
//! scripts once per run). A track's streams are its transcodings: a progressive MP3 when offered, and HLS in MP3,
//! AAC or Opus.

use crate::extract::util::{date_from_unix, enc, host, jnum, jstr, path_parts, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use regex::Regex;
use serde_json::Value;
use std::sync::{Mutex, OnceLock};

const API: &str = "https://api-v2.soundcloud.com";
const RESERVED: &[&str] = &[
    "discover", "stream", "search", "you", "upload", "charts", "settings", "messages", "notifications", "pages",
    "terms-of-use", "people", "mobile", "signin", "feed", "jobs", "pro", "imprint", "creators", "popular", "tags",
];

pub fn matches(url: &str) -> bool {
    let h = host(url);
    if h == "on.soundcloud.com" {
        return true;
    }
    if embedded(url).is_some() {
        return true;
    }
    if h == "api.soundcloud.com" || h == "api-v2.soundcloud.com" {
        return path_parts(url).first().is_some_and(|p| p == "tracks" || p == "playlists" || p == "users");
    }
    let p = path_parts(url);
    // `discover/sets/<name>`: SoundCloud's own sets (charts, weekly mixes).
    if h == "soundcloud.com" && p.len() >= 3 && p[0] == "discover" && p[1] == "sets" {
        return true;
    }
    h == "soundcloud.com" && !p.is_empty() && !RESERVED.contains(&p[0].as_str())
}

/// The link inside a player embed (`w.soundcloud.com/player/?url=<link>`), with its secret token if any.
fn embedded(url: &str) -> Option<String> {
    if !matches!(host(url).as_str(), "w.soundcloud.com" | "player.soundcloud.com" | "p.soundcloud.com") || path_parts(url).first().map(String::as_str) != Some("player") {
        return None;
    }
    let inner = crate::extract::util::query_param(url, "url").filter(|u| u.starts_with("http"))?;
    Some(match crate::extract::util::query_param(url, "secret_token") {
        Some(t) if !inner.contains("secret_token=") => format!("{inner}{}secret_token={}", if inner.contains('?') { '&' } else { '?' }, enc(&t)),
        _ => inner,
    })
}

fn client_id_cache() -> &'static Mutex<Option<String>> {
    static C: OnceLock<Mutex<Option<String>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(None))
}

async fn client_id(http: &Http) -> Result<String> {
    if let Some(c) = client_id_cache().lock().unwrap().clone() {
        return Ok(c);
    }
    static SRC: OnceLock<Regex> = OnceLock::new();
    static ID: OnceLock<Regex> = OnceLock::new();
    let src = SRC.get_or_init(|| Regex::new(r#"<script[^>]+src="(https://a-v2\.sndcdn\.com/assets/[^"]+\.js)""#).unwrap());
    let idre = ID.get_or_init(|| Regex::new(r#"client_id\s*:\s*"([0-9a-zA-Z]{32})""#).unwrap());
    let (_, page) = http.get_text("https://soundcloud.com/", &[]).await?;
    let scripts: Vec<String> = src.captures_iter(&page).map(|c| c[1].to_string()).collect();
    // The id lives in one of the last bundles.
    for s in scripts.iter().rev() {
        if let Ok((_, js)) = http.get_text(s, &[]).await {
            if let Some(c) = idre.captures(&js) {
                let id = c[1].to_string();
                *client_id_cache().lock().unwrap() = Some(id.clone());
                return Ok(id);
            }
        }
    }
    Err(ExtractError::parse("could not find SoundCloud's client id"))
}

async fn api(http: &Http, path_and_query: &str) -> Result<Value> {
    let cid = client_id(http).await?;
    let sep = if path_and_query.contains('?') { '&' } else { '?' };
    let full = if path_and_query.starts_with("http") { path_and_query.to_string() } else { format!("{API}{path_and_query}") };
    http.get_json(&format!("{full}{sep}client_id={cid}"), &[]).await
}

fn codec_of(preset: &str, mime: &str) -> (&'static str, &'static str) {
    if preset.starts_with("mp3") || mime.contains("mpeg") {
        ("mp3", "mp3")
    } else if preset.starts_with("opus") || mime.contains("ogg") {
        ("opus", "opus")
    } else {
        ("aac", "m4a")
    }
}

async fn track(http: &Http, d: &Value) -> Result<Media> {
    let id = jstr(d, &["id"]).ok_or_else(|| ExtractError::parse("SoundCloud track without an id"))?;
    let auth = jstr(d, &["track_authorization"]).unwrap_or_default();
    let tcs: Vec<&Value> = d["media"]["transcodings"].as_array().map(|a| a.iter().collect()).unwrap_or_default();
    let full_exists = tcs.iter().any(|t| t["snipped"].as_bool() != Some(true));
    let mut formats = Vec::new();
    for t in tcs {
        if full_exists && t["snipped"].as_bool() == Some(true) {
            continue;
        }
        let (Some(link), Some(proto)) = (jstr(t, &["url"]), jstr(t, &["format", "protocol"])) else { continue };
        if proto.contains("encrypted") {
            continue;
        }
        let preset = jstr(t, &["preset"]).unwrap_or_default();
        let mime = jstr(t, &["format", "mime_type"]).unwrap_or_default();
        let sep = if link.contains('?') { '&' } else { '?' };
        let Ok(r) = api(http, &format!("{link}{sep}track_authorization={}", enc(&auth))).await else { continue };
        let Some(stream) = jstr(&r, &["url"]) else { continue };
        let (codec, ext) = codec_of(&preset, &mime);
        let id = format!("{proto}_{preset}");
        let mut f = if proto == "progressive" { Format::http(&id, &stream, ext) } else { Format::hls(&id, &stream) };
        f.ext = ext.into();
        f = f.audio_only(codec);
        f.abr = Some(match preset.as_str() {
            p if p.starts_with("mp3") => 128.0,
            p if p.starts_with("opus") => 64.0,
            p => p.split('_').nth(1).and_then(|k| k.trim_end_matches('k').parse().ok()).unwrap_or(96.0),
        });
        f.tbr = f.abr;
        // Progressive first: one plain file.
        f.preference = Some(if proto == "progressive" { 1 } else { 0 });
        formats.push(f);
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("SoundCloud offers no stream of this track (Go+ only or blocked here)"));
    }
    let ts = jstr(d, &["created_at"]).and_then(|t| unix_from_iso(&t));
    let art = jstr(d, &["artwork_url"]).or_else(|| jstr(d, &["user", "avatar_url"])).map(|u| u.replace("-large.", "-t500x500."));
    Ok(Media {
        id,
        title: jstr(d, &["title"]).unwrap_or_else(|| "track".into()),
        extractor: "soundcloud".into(),
        webpage_url: jstr(d, &["permalink_url"]).unwrap_or_default(),
        uploader: jstr(d, &["user", "username"]),
        uploader_id: jstr(d, &["user", "permalink"]),
        duration: jnum(d, &["full_duration"]).or_else(|| jnum(d, &["duration"])).map(|ms| ms / 1000.0),
        description: jstr(d, &["description"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        view_count: jnum(d, &["playback_count"]).map(|x| x as u64),
        like_count: jnum(d, &["likes_count"]).map(|x| x as u64),
        tags: jstr(d, &["genre"]).into_iter().collect(),
        thumbnail: art,
        formats,
        ..Default::default()
    })
}

fn entry_of(t: &Value) -> Option<Entry> {
    Some(Entry {
        url: jstr(t, &["permalink_url"])?,
        id: jstr(t, &["id"]),
        title: jstr(t, &["title"]),
        duration: jnum(t, &["duration"]).map(|ms| ms / 1000.0),
        uploader: jstr(t, &["user", "username"]),
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(inner) = embedded(url) {
        return Ok(Extracted::Url { url: inner });
    }
    let mut page = url.split(['?', '#']).next().unwrap_or(url).trim_end_matches('/').to_string();
    // A private item's API link carries its secret token, which `resolve` needs.
    if matches!(host(url).as_str(), "api.soundcloud.com" | "api-v2.soundcloud.com") {
        if let Some(t) = crate::extract::util::query_param(url, "secret_token") {
            page = format!("{page}?secret_token={}", enc(&t));
        }
    }
    if host(&page) == "on.soundcloud.com" {
        page = http.probe(&page, &[]).await?.0;
    }
    // `/user/tracks`, `/user/popular-tracks` and the like list the artist's tracks.
    let p = path_parts(&page);
    if host(&page) == "soundcloud.com" && p.len() == 2 && matches!(p[1].as_str(), "tracks" | "popular-tracks" | "sets" | "albums" | "reposts" | "likes") {
        page = format!("https://soundcloud.com/{}", p[0]);
    }
    let d = api(http, &format!("/resolve?url={}", enc(&page))).await?;
    match jstr(&d, &["kind"]).as_deref() {
        Some("track") => Ok(Extracted::Video(track(http, &d).await?)),
        Some("playlist" | "system-playlist") => {
            let tracks: Vec<&Value> = d["tracks"].as_array().map(|a| a.iter().collect()).unwrap_or_default();
            // Sets list only ids past the first few tracks; fill those in, 50 at a time.
            let missing: Vec<String> = tracks.iter().filter(|t| t.get("permalink_url").is_none()).filter_map(|t| jstr(t, &["id"])).collect();
            let mut filled = std::collections::HashMap::new();
            for chunk in missing.chunks(50) {
                if let Ok(Value::Array(a)) = api(http, &format!("/tracks?ids={}", chunk.join("%2C"))).await {
                    for t in a {
                        if let Some(id) = jstr(&t, &["id"]) {
                            filled.insert(id, t);
                        }
                    }
                }
            }
            let entries = tracks
                .iter()
                .filter_map(|t| match jstr(t, &["id"]).and_then(|id| filled.get(&id)) {
                    Some(full) => entry_of(full),
                    None => entry_of(t),
                })
                .collect();
            Ok(Extracted::Playlist(Playlist {
                id: jstr(&d, &["id"]).unwrap_or_default(),
                title: jstr(&d, &["title"]).unwrap_or_else(|| "set".into()),
                extractor: "soundcloud:set".into(),
                webpage_url: jstr(&d, &["permalink_url"]).unwrap_or(page),
                uploader: jstr(&d, &["user", "username"]),
                entries,
            }))
        }
        Some("user") => {
            let uid = jstr(&d, &["id"]).unwrap_or_default();
            let mut entries = Vec::new();
            let mut next = Some(format!("/users/{uid}/tracks?limit=200&linked_partitioning=1"));
            for _ in 0..25 {
                let Some(n) = next.take() else { break };
                let r = api(http, &n).await?;
                entries.extend(r["collection"].as_array().into_iter().flatten().filter_map(entry_of));
                next = jstr(&r, &["next_href"]);
            }
            Ok(Extracted::Playlist(Playlist {
                id: uid,
                title: format!("{} (tracks)", jstr(&d, &["username"]).unwrap_or_default()),
                extractor: "soundcloud:user".into(),
                webpage_url: page,
                uploader: jstr(&d, &["username"]),
                entries,
            }))
        }
        other => Err(ExtractError::unsupported(&format!("{url} (a SoundCloud {})", other.unwrap_or("page")))),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn links() {
        assert!(super::matches("http://soundcloud.com/ethmusic/lostin-powers-she-so-heavy"));
        assert!(super::matches("https://soundcloud.com/ethmusic/sets/x"));
        assert!(super::matches("https://on.soundcloud.com/abc"));
        assert!(!super::matches("https://soundcloud.com/discover"));
        assert!(super::matches("https://soundcloud.com/discover/sets/weekly::flacmatic"));
        assert!(super::matches("https://api.soundcloud.com/users/30909869"));
        assert_eq!(
            super::embedded("https://w.soundcloud.com/player/?visual=true&url=https%3A%2F%2Fapi.soundcloud.com%2Fplaylists%2F922213810&show_artwork=true&secret_token=s-ziYey").as_deref(),
            Some("https://api.soundcloud.com/playlists/922213810?secret_token=s-ziYey")
        );
        assert_eq!(super::embedded("https://soundcloud.com/player/?url=https%3A%2F%2Fx"), None);
        assert_eq!(super::codec_of("aac_160k", "audio/mp4"), ("aac", "m4a"));
        assert_eq!(super::codec_of("mp3_0_0", "audio/mpeg"), ("mp3", "mp3"));
    }
}
