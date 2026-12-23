//! Nina Protocol releases (`www.ninaprotocol.com/releases/<public key or slug>`): the release API lists the album's
//! tracks (direct audio files on Arweave) with the publisher and hub. A release is a list of its tracks; a track is
//! `<release>#dx-item=<n>`.

use super::common::{item_link, re, split_item};
use crate::extract::util::{date_from_unix, jnum, jstr, mime_ext, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;
use std::sync::OnceLock;

fn release_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?ninaprotocol\.com/releases/([^/#?]+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    release_id(url).is_some()
}

/// The tracks that have a file link, numbered from 1.
fn tracks(release: &Value) -> Vec<(usize, &Value)> {
    release["metadata"]["properties"]["files"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|t| jstr(t, &["uri"]).is_some_and(|u| u.starts_with("http")))
        .enumerate()
        .map(|(i, t)| (i + 1, t))
        .collect()
}

fn track_media(release: &Value, id: &str, n: usize, track: &Value, url: &str) -> Media {
    let uri = jstr(track, &["uri"]).unwrap_or_default();
    let ext = jstr(track, &["type"]).and_then(|t| mime_ext(&t).map(str::to_string)).unwrap_or_else(|| "mp3".into());
    let timestamp = jstr(release, &["datetime"]).and_then(|d| unix_from_iso(&d));
    let tags = release["metadata"]["properties"]["tags"].as_array().into_iter().flatten().filter_map(|t| t.as_str().map(str::to_string)).collect();
    Media {
        id: format!("{id}_{n}"),
        title: jstr(track, &["track_title"]).unwrap_or_else(|| format!("Track {n}")),
        extractor: "NinaProtocol".into(),
        webpage_url: url.to_string(),
        uploader: jstr(release, &["publisherAccount", "handle"]),
        uploader_id: jstr(release, &["publisherAccount", "publicKey"]),
        channel: jstr(release, &["hub", "handle"]),
        channel_id: jstr(release, &["hub", "publicKey"]),
        thumbnail: jstr(release, &["metadata", "image"]).filter(|u| u.starts_with("http")),
        duration: jnum(track, &["duration"]),
        timestamp,
        upload_date: timestamp.map(date_from_unix),
        tags,
        playlist: jstr(release, &["metadata", "properties", "title"]),
        playlist_index: Some(n),
        formats: vec![Format::http(&ext, &uri, &ext).audio_only(&ext)],
        ..Default::default()
    }
}

fn playlist(release: &Value, id: &str, page: &str) -> Playlist {
    Playlist {
        id: id.to_string(),
        title: jstr(release, &["metadata", "name"]).unwrap_or_else(|| id.to_string()),
        extractor: "NinaProtocol".into(),
        webpage_url: page.to_string(),
        uploader: jstr(release, &["publisherAccount", "handle"]),
        entries: tracks(release)
            .into_iter()
            .map(|(n, t)| Entry {
                url: item_link(page, &n.to_string()),
                id: Some(format!("{id}_{n}")),
                title: jstr(t, &["track_title"]),
                duration: jnum(t, &["duration"]),
                ..Default::default()
            })
            .collect(),
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (page, item) = split_item(url);
    let key = release_id(&page).ok_or_else(|| ExtractError::unsupported(url))?;
    let d = http.get_json(&format!("https://api.ninaprotocol.com/v1/releases/{key}"), &[]).await?;
    let release = &d["release"];
    if !release.is_object() {
        return Err(ExtractError::unavailable("Nina Protocol: release not found"));
    }
    let id = jstr(release, &["publicKey"]).unwrap_or(key);
    match item.and_then(|i| i.parse::<usize>().ok()) {
        Some(n) => {
            let (_, t) = tracks(release).into_iter().find(|(i, _)| *i == n).ok_or_else(|| ExtractError::unavailable("Nina Protocol: no such track"))?;
            Ok(Extracted::Video(track_media(release, &id, n, t, &page)))
        }
        None => Ok(Extracted::Playlist(playlist(release, &id, &page))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls_and_parse() {
        assert_eq!(release_id("https://www.ninaprotocol.com/releases/f-g-s-american-shield").as_deref(), Some("f-g-s-american-shield"));
        assert!(!matches("https://www.ninaprotocol.com/hubs/x"));
        let r = json!({"publicKey": "3Svs", "datetime": "2023-12-01T08:00:10.000Z",
            "publisherAccount": {"handle": "ppmrecs", "publicKey": "2bGj"}, "hub": {"handle": "ppm", "publicKey": "4ceG"},
            "metadata": {"name": "The Spatulas - March Chant", "image": "https://www.arweave.net/V",
                "properties": {"title": "March Chant", "tags": ["punk"], "files": [
                    {"uri": "https://arweave.net/a", "track_title": "March Chant In April", "type": "audio/mpeg", "duration": 152, "track": 1},
                    {"uri": null}, {"uri": "https://arweave.net/b", "track_title": "Rescue Mission", "type": "audio/mpeg"}]}}});
        let p = playlist(&r, "3Svs", "https://www.ninaprotocol.com/releases/3Svs");
        assert_eq!(p.entries.len(), 2);
        assert_eq!(p.entries[1].url, "https://www.ninaprotocol.com/releases/3Svs#dx-item=2");
        let (n, t) = tracks(&r)[0];
        let m = track_media(&r, "3Svs", n, t, "u");
        assert_eq!((m.id.as_str(), m.title.as_str(), m.duration), ("3Svs_1", "March Chant In April", Some(152.0)));
        assert_eq!(m.formats[0].ext, "mp3");
        assert_eq!(m.upload_date.as_deref(), Some("20231201"));
    }
}
