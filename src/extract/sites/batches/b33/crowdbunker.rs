//! CrowdBunker (`crowdbunker.com/v/<id>`, and a channel `crowdbunker.com/@<name>`) through its API at
//! `api.divulg.org`: a video's DASH and HLS manifests, captions and metadata; a channel's posts, page by page.

use super::common::cap;
use crate::extract::util::{date_from_iso, jnum, jstr};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle, Thumbnail};
use serde_json::Value;

const ACCEPT: (&str, &str) = ("Accept", "application/json, text/plain, */*");

#[derive(Debug, PartialEq)]
enum Kind {
    Video(String),
    Channel(String),
}

fn kind(url: &str) -> Option<Kind> {
    if let Some(v) = cap(r"^https?://(?:www\.)?crowdbunker\.com/v/([^/?#$&]+)", url, "") {
        return Some(Kind::Video(v));
    }
    cap(r"^https?://(?:www\.)?crowdbunker\.com/@([^/?#$&]+)", url, "").map(Kind::Channel)
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

async fn api(http: &Http, path: &str) -> Result<Value> {
    http.get_json(&format!("https://api.divulg.org/{path}"), &[ACCEPT, ("Origin", "https://crowdbunker.com"), ("Referer", "https://crowdbunker.com/")]).await
}

fn media_from(d: &Value, id: &str) -> Media {
    let v = &d["video"];
    let mut formats = Vec::new();
    if let Some(u) = jstr(v, &["dashManifest", "url"]).filter(|u| u.starts_with("http")) {
        formats.push(Format::dash("dash", &u));
    }
    if let Some(u) = jstr(v, &["hlsManifest", "url"]).filter(|u| u.starts_with("http")) {
        formats.push(Format::hls("hls", &u));
    }
    let mut subtitles = std::collections::BTreeMap::new();
    for s in v["captions"].as_array().into_iter().flatten() {
        if let Some(u) = jstr(s, &["file", "url"]) {
            let ext = crate::extract::util::url_ext(&u).unwrap_or_else(|| "vtt".into());
            subtitles.entry(jstr(s, &["languageCode"]).unwrap_or_else(|| "fr".into())).or_insert_with(Vec::new).push(Subtitle { url: u, ext, name: None });
        }
    }
    let thumbnails: Vec<Thumbnail> = v["thumbnails"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| Some(Thumbnail { url: jstr(t, &["url"])?, width: jnum(t, &["width"]).map(|x| x as u32), height: jnum(t, &["height"]).map(|x| x as u32) }))
        .collect();
    Media {
        id: id.to_string(),
        title: jstr(v, &["title"]).unwrap_or_else(|| id.to_string()),
        extractor: "CrowdBunker".into(),
        webpage_url: format!("https://crowdbunker.com/v/{id}"),
        description: jstr(v, &["description"]),
        view_count: jnum(v, &["viewCount"]).map(|n| n as u64),
        like_count: jnum(d, &["likesCount"]).map(|n| n as u64),
        duration: jnum(v, &["duration"]),
        uploader: jstr(d, &["channel", "name"]),
        uploader_id: jstr(d, &["channel", "id"]),
        upload_date: jstr(v, &["publishedAt"]).or_else(|| jstr(v, &["createdAt"])).and_then(|t| date_from_iso(&t)),
        thumbnail: thumbnails.iter().max_by_key(|t| t.width.unwrap_or(0)).map(|t| t.url.clone()),
        thumbnails,
        formats,
        subtitles,
        ..Default::default()
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let forbidden = |e: ExtractError| if e.code == "HTTP_FORBIDDEN" { ExtractError::new("HTTP_FORBIDDEN", "CrowdBunker's API refused this request (it refuses some networks; try --proxy)") } else { e };
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Video(id) => {
            let d = api(http, &format!("post/{id}/details")).await.map_err(forbidden)?;
            let m = media_from(&d, &id);
            if m.formats.is_empty() {
                return Err(ExtractError::unavailable("CrowdBunker: no stream for this video"));
            }
            Ok(Extracted::Video(m))
        }
        Kind::Channel(name) => {
            let mut entries = Vec::new();
            let mut last: Option<String> = None;
            for _ in 0..500 {
                let q = last.as_ref().map(|l| format!("?after={}", crate::extract::util::enc(l))).unwrap_or_default();
                let d = api(http, &format!("organization/{name}/posts{q}")).await.map_err(forbidden)?;
                for it in d["items"].as_array().into_iter().flatten() {
                    let Some(uid) = jstr(it, &["uid"]) else { continue };
                    entries.push(Entry { url: format!("https://crowdbunker.com/v/{uid}"), id: Some(uid), title: jstr(it, &["video", "title"]), duration: jnum(it, &["video", "duration"]), ..Default::default() });
                }
                last = jstr(&d, &["last"]);
                if last.is_none() {
                    break;
                }
            }
            Ok(Extracted::Playlist(Playlist {
                id: name.clone(),
                title: name.clone(),
                extractor: "CrowdBunkerChannel".into(),
                webpage_url: format!("https://crowdbunker.com/@{name}"),
                uploader: None,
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
        assert_eq!(kind("https://crowdbunker.com/v/0z4Kms8pi8I"), Some(Kind::Video("0z4Kms8pi8I".into())));
        assert_eq!(kind("https://crowdbunker.com/@Milan_UHRIN"), Some(Kind::Channel("Milan_UHRIN".into())));
        assert!(!matches("https://crowdbunker.com/"));
    }

    #[test]
    fn details() {
        let d = json!({"video": {"title": "T", "dashManifest": {"url": "https://c/x.mpd"}, "hlsManifest": {"url": "https://c/x.m3u8"}, "duration": 3731,
            "publishedAt": "2022-01-22T12:00:00Z", "captions": [{"languageCode": "en", "file": {"url": "https://c/en.vtt"}}],
            "thumbnails": [{"url": "https://c/s.jpg", "width": 100}, {"url": "https://c/l.jpg", "width": 1000}]},
            "channel": {"name": "Milan", "id": "abc"}, "likesCount": 4});
        let m = media_from(&d, "0z4Kms8pi8I");
        assert_eq!(m.formats.len(), 2);
        assert_eq!(m.upload_date.as_deref(), Some("20220122"));
        assert_eq!(m.thumbnail.as_deref(), Some("https://c/l.jpg"));
        assert!(m.subtitles.contains_key("en"));
    }
}
