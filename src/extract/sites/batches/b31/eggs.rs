//! Eggs (`eggs.mu/artist/<artist>/song/<uuid>`, and an artist's songs at `eggs.mu/artist/<artist>`): the app API
//! (`app-front-api.eggs.mu/v1`) gives the song's signed M4A, or the YouTube video it is published as.

use crate::extract::util::{jstr, ju64, path_parts, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;

const API: &str = "https://app-front-api.eggs.mu/v1";

enum Kind {
    Song(String),
    Artist(String),
}

fn kind(url: &str) -> Option<Kind> {
    let u = url::Url::parse(url).ok()?;
    if u.host_str()? != "eggs.mu" {
        return None;
    }
    let p = path_parts(url);
    match p.as_slice() {
        [a, _, s, id] if a == "artist" && s == "song" && !id.is_empty() && id.chars().all(|c| c.is_ascii_hexdigit() || c == '-') => {
            Some(Kind::Song(id.clone()))
        }
        [a, who] if a == "artist" && !who.is_empty() && who.chars().all(|c| c.is_alphanumeric() || c == '_') => Some(Kind::Artist(who.clone())),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// The device id the app sends: random per run, as yt-dlp does.
fn device_id() -> String {
    let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    format!("{:016x}", (n as u64) ^ ((std::process::id() as u64) << 32))
}

async fn api(http: &Http, endpoint: &str, device: &str) -> Result<Value> {
    http.get_json(&format!("{API}/{endpoint}"), &[("Accept", "*/*"), ("apVersion", "8.2.00"), ("deviceName", "Android"), ("deviceId", device)]).await
}

fn song_page(d: &Value) -> Option<String> {
    Some(format!("https://eggs.mu/artist/{}/song/{}", jstr(d, &["artist", "artistName"])?, jstr(d, &["musicId"])?))
}

/// A song: its YouTube video, or the M4A file.
fn song(d: &Value, url: &str) -> Result<Extracted> {
    if let Some(yt) = jstr(d, &["youtubeUrl"]).filter(|u| u.starts_with("http")) {
        return Ok(Extracted::Url { url: yt });
    }
    let id = jstr(d, &["musicId"]).ok_or_else(|| ExtractError::unavailable("Eggs: this song does not exist"))?;
    let file = jstr(d, &["musicDataPath"]).filter(|u| u.starts_with("http")).ok_or_else(|| ExtractError::unavailable("Eggs: no audio for this song"))?;
    let ts = jstr(d, &["releaseDate"]).and_then(|t| unix_from_iso(&t));
    Ok(Extracted::Video(Media {
        title: jstr(d, &["musicTitle"]).unwrap_or_else(|| id.clone()),
        webpage_url: song_page(d).unwrap_or_else(|| url.to_string()),
        id,
        extractor: "eggs:single".into(),
        uploader: jstr(d, &["artist", "displayName"]),
        uploader_id: jstr(d, &["artist", "artistId"]),
        view_count: ju64(d, &["numberOfMusicPlays"]),
        like_count: ju64(d, &["numberOfLikes"]),
        thumbnail: jstr(d, &["imageDataPath"]),
        timestamp: ts,
        upload_date: ts.map(crate::extract::util::date_from_unix),
        tags: d["tags"].as_array().into_iter().flatten().filter_map(|t| t.as_str().map(str::to_string)).collect(),
        formats: vec![Format::http("m4a", &file, "m4a").audio_only("aac")],
        ..Default::default()
    }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let device = device_id();
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Song(id) => song(&api(http, &format!("musics/{id}"), &device).await?, url),
        Kind::Artist(who) => {
            let artist = api(http, &format!("artists/{who}"), &device).await?;
            let songs = api(http, &format!("artists/{who}/musics"), &device).await?;
            let entries: Vec<Entry> = songs["data"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|d| {
                    let link = jstr(d, &["youtubeUrl"]).filter(|u| u.starts_with("http")).or_else(|| song_page(d))?;
                    Some(Entry { url: link, id: jstr(d, &["musicId"]), title: jstr(d, &["musicTitle"]), uploader: jstr(d, &["artist", "displayName"]), ..Default::default() })
                })
                .collect();
            if entries.is_empty() {
                return Err(ExtractError::unavailable("Eggs: this artist has no songs"));
            }
            Ok(Extracted::Playlist(Playlist {
                title: jstr(&artist, &["displayName"]).unwrap_or_else(|| who.clone()),
                uploader: jstr(&artist, &["displayName"]),
                id: who,
                extractor: "eggs:artist".into(),
                webpage_url: url.to_string(),
                entries,
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert!(matches!(kind("https://eggs.mu/artist/32_sunny_girl/song/0e95fd1d-4d61-4d5b-8b18-6092c551da90"), Some(Kind::Song(id)) if id == "0e95fd1d-4d61-4d5b-8b18-6092c551da90"));
        assert!(matches!(kind("https://eggs.mu/artist/32_sunny_girl"), Some(Kind::Artist(a)) if a == "32_sunny_girl"));
        assert!(matches!(kind("https://eggs.mu/artist/KAMO_3pband/"), Some(Kind::Artist(_))));
        assert!(!matches("https://eggs.mu/ranking"));
        assert_eq!(device_id().len(), 16);
    }

    #[test]
    fn songs() {
        let d: Value = serde_json::from_str(r#"{"artist":{"artistId":"1607","artistName":"32_sunny_girl","displayName":"Sunny Girl"},"musicId":"0e95","musicTitle":"シネマと信号","musicDataPath":"https://music-pro.eggs.mu/musics/0e95.m4a?e=1","youtubeUrl":null,"releaseDate":"2024-11-11T12:15:27+00:00","tags":["SunnyGirl"]}"#).unwrap();
        let Extracted::Video(m) = song(&d, "u").unwrap() else { panic!() };
        assert_eq!(m.webpage_url, "https://eggs.mu/artist/32_sunny_girl/song/0e95");
        assert_eq!(m.uploader_id.as_deref(), Some("1607"));
        assert_eq!(m.timestamp, Some(1731327327));
        assert!(m.formats[0].is_audio_only());
        let yt: Value = serde_json::from_str(r#"{"musicId":"1","youtubeUrl":"https://www.youtube.com/watch?v=80cLKA2wnoA"}"#).unwrap();
        assert!(matches!(song(&yt, "u").unwrap(), Extracted::Url { .. }));
    }
}
