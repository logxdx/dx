//! Locipo (Tokai TV, `locipo.jp/creative/<uuid>`, `locipo.jp/embed/?id=<uuid>`; lists `locipo.jp/playlist/<uuid>` and
//! `locipo.jp/series/<n>`). A creative's API answer names its STREAKS media (project `locipo-prod`); the page's Nuxt
//! config holds the STREAKS playback API key. Japan only: STREAKS answers GEO_RESTRICTED elsewhere (GEO_BLOCKED). A
//! creative link with `?list=<playlist>` is the playlist (as yt-dlp's default `--yes-playlist`).

use super::common::{js_after, re};
use crate::extract::util::{date_from_unix, jnum, jstr, query_param, unix_from_iso, url_ext};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle};
use serde_json::Value;
use std::sync::OnceLock;

const API: &str = "https://web-api.locipo.jp";
const UUID: &str = r"[\da-f]{8}(?:-[\da-f]{4}){3}-[\da-f]{12}";

fn creative(url: &str) -> Option<String> {
    static A: OnceLock<regex::Regex> = OnceLock::new();
    static B: OnceLock<regex::Regex> = OnceLock::new();
    re(&A, &format!(r"^https?://locipo\.jp/creative/({UUID})"))
        .captures(url)
        .or_else(|| re(&B, &format!(r"^https?://locipo\.jp/embed/?\?(?:[^#]+&)?id=({UUID})")).captures(url))
        .map(|c| c[1].to_string())
}

/// ("playlists" or "series", id).
fn list(url: &str) -> Option<(String, String)> {
    static P: OnceLock<regex::Regex> = OnceLock::new();
    static S: OnceLock<regex::Regex> = OnceLock::new();
    if let Some(c) = re(&P, &format!(r"^https?://locipo\.jp/playlist/({UUID})")).captures(url) {
        return Some(("playlists".into(), c[1].to_string()));
    }
    re(&S, r"^https?://locipo\.jp/series/(\d+)").captures(url).map(|c| ("series".into(), c[1].to_string()))
}

pub fn matches(url: &str) -> bool {
    creative(url).is_some() || list(url).is_some()
}

fn streaks_error(r: &Value, status: u16) -> ExtractError {
    let code = jstr(r, &["code"]).unwrap_or_default();
    let msg = jstr(r, &["message"]).unwrap_or_default();
    match code.as_str() {
        "GEO_RESTRICTED" | "PLAYBACK_FORBIDDEN" => ExtractError::new("GEO_BLOCKED", format!("Locipo: {msg} (it plays only in Japan; try --proxy)")),
        "MEDIA_NOT_FOUND" | "NOT_FOUND" => ExtractError::unavailable(format!("Locipo: media not found ({msg})")),
        _ => ExtractError::new("HTTP_STATUS", format!("Locipo: STREAKS answered {status}: {code} {msg}")),
    }
}

/// The STREAKS answer's HLS sources (DRM-only ones skipped) and subtitles, into `m`.
fn streaks_into(r: &Value, m: &mut Media) -> Result<()> {
    let mut drm = false;
    for s in r["sources"].as_array().into_iter().flatten() {
        let Some(src) = jstr(s, &["src"]).filter(|u| u.starts_with("http")) else { continue };
        if s["key_systems"].as_object().is_some_and(|k| !k.is_empty()) {
            drm = true;
            continue;
        }
        let ty = jstr(s, &["type"]).unwrap_or_default().to_ascii_lowercase();
        if ty.contains("mpegurl") || url_ext(&src).as_deref() == Some("m3u8") {
            m.formats.push(Format::hls(&format!("hls-{}", m.formats.len()), &src));
        }
    }
    if m.formats.is_empty() {
        return Err(if drm { ExtractError::drm("Locipo") } else { ExtractError::unavailable("Locipo: no HLS stream") });
    }
    for t in r["tracks"].as_array().into_iter().flatten() {
        let Some(src) = jstr(t, &["src"]).filter(|u| u.starts_with("http")) else { continue };
        if matches!(jstr(t, &["kind"]).as_deref(), Some("captions" | "subtitles")) {
            let lang = jstr(t, &["srclang"]).map(|l| l.to_lowercase()).unwrap_or_else(|| "ja".into());
            m.subtitles.entry(lang).or_default().push(Subtitle { ext: url_ext(&src).unwrap_or_else(|| "vtt".into()), url: src, name: jstr(t, &["label"]) });
        }
    }
    if m.duration.is_none() {
        m.duration = jnum(r, &["duration"]).filter(|d| *d > 0.0);
    }
    if m.thumbnail.is_none() {
        m.thumbnail = jstr(r, &["thumbnail", "src"]).or_else(|| jstr(r, &["poster", "src"]));
    }
    Ok(())
}

fn base_media(c: &Value, id: &str, url: &str) -> Media {
    let ts = jstr(c, &["publication_started_at"]).and_then(|t| unix_from_iso(&t));
    Media {
        id: id.to_string(),
        title: jstr(c, &["name"]).unwrap_or_else(|| id.to_string()),
        extractor: "Locipo".into(),
        webpage_url: url.to_string(),
        description: jstr(c, &["description"]).map(|d| d.trim().to_string()),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        uploader: jstr(&c["company"], &["name"]),
        tags: jstr(c, &["keyword"]).map(|k| k.split(',').map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).collect()).unwrap_or_default(),
        ..Default::default()
    }
}

async fn list_extract(http: &Http, url: &str, kind: &str, id: &str) -> Result<Extracted> {
    let mut entries = Vec::new();
    let mut title = None;
    let mut offset = 0u64;
    loop {
        let v = http.get_json(&format!("{API}/{kind}/{id}/creatives?premium=false&live=false&limit=100&offset={offset}"), &[]).await?;
        let items = v["items"].as_array().cloned().unwrap_or_default();
        for it in &items {
            let key = if kind == "playlists" { "playlist" } else { "series" };
            title = title.or_else(|| jstr(&it[key], &["name"]));
            if let Some(cid) = jstr(it, &["id"]) {
                entries.push(Entry { url: format!("https://locipo.jp/creative/{cid}"), id: Some(cid), title: jstr(it, &["name"]), ..Default::default() });
            }
        }
        offset += 100;
        let total = jnum(&v, &["total"]).unwrap_or(0.0) as u64;
        if items.is_empty() || offset >= total || offset > 20_000 {
            break;
        }
    }
    Ok(Extracted::Playlist(Playlist {
        id: id.to_string(),
        title: title.unwrap_or_else(|| id.to_string()),
        extractor: "LocipoPlaylist".into(),
        webpage_url: url.to_string(),
        entries,
        ..Default::default()
    }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some((kind, id)) = list(url) {
        return list_extract(http, url, &kind, &id).await;
    }
    let id = creative(url).ok_or_else(|| ExtractError::unsupported(url))?;
    if let Some(pl) = query_param(url, "list").filter(|l| regex::Regex::new(&format!("^{UUID}$")).map(|r| r.is_match(l)).unwrap_or(false)) {
        return list_extract(http, url, "playlists", &pl).await;
    }
    let c = http.get_json(&format!("{API}/creatives/{id}"), &[]).await?;
    let media_id = jstr(&c, &["media_id"]).ok_or_else(|| ExtractError::unavailable("Locipo: this creative has no media"))?;
    let (_, html) = http.get_text(url, &[]).await?;
    let config = js_after(&html, r"window\.__NUXT__\.config\s*=").unwrap_or(Value::Null);
    let key = jstr(&config, &["public", "streaksVodPlaybackApiKey"]).ok_or_else(|| ExtractError::parse("Locipo: no STREAKS API key on the page"))?;
    let (status, r) = http
        .get_json_status(
            &format!("https://playback.api.streaks.jp/v1/projects/locipo-prod/medias/{media_id}"),
            &[("Accept", "application/json"), ("Origin", "https://locipo.jp"), ("Referer", "https://locipo.jp/"), ("X-Streaks-Api-Key", key.as_str())],
        )
        .await?;
    if status >= 400 {
        return Err(streaks_error(&r, status));
    }
    let mut m = base_media(&c, &id, url);
    streaks_into(&r, &mut m)?;
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links() {
        assert_eq!(creative("https://locipo.jp/creative/fb5ffeaa-398d-45ce-bb49-0e221b5f94f1").as_deref(), Some("fb5ffeaa-398d-45ce-bb49-0e221b5f94f1"));
        assert_eq!(creative("https://locipo.jp/embed/?id=71a334a0-2b25-406f-9d96-88f341f571c2").as_deref(), Some("71a334a0-2b25-406f-9d96-88f341f571c2"));
        assert_eq!(list("https://locipo.jp/playlist/35d3dd2b-531d-4824-8575-b1c527d29538"), Some(("playlists".into(), "35d3dd2b-531d-4824-8575-b1c527d29538".into())));
        assert_eq!(list("https://locipo.jp/series/503"), Some(("series".into(), "503".into())));
        assert!(!matches("https://locipo.jp/"));
    }

    #[test]
    fn answers() {
        let c = json!({"name": "リアルカレカノ#4", "publication_started_at": "2024-03-30T09:00:00+00:00", "keyword": "伊達さゆり, 声優", "company": {"name": "東海テレビ"}});
        let mut m = base_media(&c, "id", "u");
        assert_eq!(m.tags, vec!["伊達さゆり".to_string(), "声優".to_string()]);
        let r = json!({"sources": [{"src": "https://x/a.m3u8", "type": "application/x-mpegURL"}], "tracks": [{"kind": "subtitles", "src": "https://x/ja.vtt", "srclang": "JA"}], "duration": 120});
        streaks_into(&r, &mut m).unwrap();
        assert_eq!(m.formats.len(), 1);
        assert!(m.subtitles.contains_key("ja"));
        assert_eq!(streaks_error(&json!({"code": "GEO_RESTRICTED", "message": "x"}), 403).code, "GEO_BLOCKED");
    }
}
