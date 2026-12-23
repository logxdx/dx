//! Simplecast podcasts through api.simplecast.com, as yt-dlp's Simplecast extractors: an episode by id
//! (`api.simplecast.com/episodes/<uuid>`, `player.simplecast.com/<uuid>`), an episode page on a show's site
//! (`<show>.simplecast.com/episodes/<slug>`) and a show's episodes (`<show>.simplecast.com`).

use super::common::{audio_format, clean_podcast_url, media, rx};
use crate::extract::util::{date_from_unix, host, jnum, jstr, ju64, path_parts, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Http, Media, Playlist, Result};
use serde_json::Value;

const API: &str = "https://api.simplecast.com";
const UUID: &str = r"^[\da-f]{8}-(?:[\da-f]{4}-){3}[\da-f]{12}$";

#[derive(Debug, PartialEq)]
enum Kind {
    /// An episode by its uuid.
    Id(String),
    /// An episode page on a show's site (looked up by its link).
    Page,
    /// A show's site (looked up by its link).
    Podcast,
}

fn kind(url: &str) -> Option<Kind> {
    let h = host(url);
    let p = path_parts(url);
    let is_uuid = |s: &str| rx(UUID).is_match(s);
    match h.as_str() {
        "api.simplecast.com" => match p.as_slice() {
            [e, id] if e == "episodes" && is_uuid(id) => Some(Kind::Id(id.clone())),
            _ => None,
        },
        "player.simplecast.com" => match p.as_slice() {
            [id, ..] if is_uuid(id) => Some(Kind::Id(id.clone())),
            _ => None,
        },
        _ => {
            let sub = h.strip_suffix(".simplecast.com")?;
            if sub.is_empty() || sub.contains('.') || matches!(sub, "api" | "cdn" | "embed" | "feeds" | "player" | "dashboard" | "help" | "blog") {
                return None;
            }
            match p.as_slice() {
                [e, _] if e == "episodes" => Some(Kind::Page),
                [] => Some(Kind::Podcast),
                [e] if e == "episodes" => Some(Kind::Podcast),
                _ => None,
            }
        }
    }
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn episode(e: &Value, series: Option<String>) -> Result<Media> {
    let id = jstr(e, &["id"]).ok_or_else(|| ExtractError::parse("Simplecast: episode without id"))?;
    let src = jstr(e, &["audio_file", "url"])
        .or_else(|| jstr(e, &["audio_file_url"]))
        .or_else(|| jstr(e, &["enclosure_url"]))
        .ok_or_else(|| ExtractError::unavailable("Simplecast gave no audio for this episode"))?;
    let mut f = audio_format("audio", &clean_podcast_url(&src), None);
    f.filesize = ju64(e, &["audio_file", "size"]).or_else(|| ju64(e, &["audio_file_size"]));
    let title = jstr(e, &["title"]).map(|t| t.trim().to_string()).unwrap_or_else(|| id.clone());
    let page = jstr(e, &["episode_url"]).unwrap_or_else(|| format!("{API}/episodes/{id}"));
    let mut m = media("simplecast", &id, &title, &page);
    m.description = jstr(e, &["description"]).map(|d| d.trim().to_string()).filter(|d| !d.is_empty());
    m.thumbnail = jstr(e, &["image_url"]);
    m.timestamp = jstr(e, &["published_at"]).and_then(|t| unix_from_iso(&t));
    m.upload_date = m.timestamp.map(date_from_unix);
    m.duration = jnum(e, &["duration"]);
    m.playlist = series.or_else(|| jstr(e, &["podcast", "title"]));
    m.uploader = m.playlist.clone();
    m.formats = vec![f];
    Ok(m)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let k = kind(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let err = |e: ExtractError| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("Simplecast: no such episode or show"),
        _ => e,
    };
    let clean = url.split(['?', '#']).next().unwrap_or(url);
    match k {
        Kind::Id(id) => {
            let e = http.get_json(&format!("{API}/episodes/{id}"), &[]).await.map_err(err)?;
            Ok(Extracted::Video(episode(&e, None)?))
        }
        Kind::Page => {
            let body = http.post_form(&format!("{API}/episodes/search"), &[("url", clean)], &[]).await.map_err(err)?;
            let e: Value = serde_json::from_str(&body).map_err(|_| ExtractError::parse("Simplecast: episode search gave no JSON"))?;
            Ok(Extracted::Video(episode(&e, None)?))
        }
        Kind::Podcast => {
            let body = http.post_form(&format!("{API}/sites/search"), &[("url", clean)], &[]).await.map_err(err)?;
            let site: Value = serde_json::from_str(&body).map_err(|_| ExtractError::parse("Simplecast: site search gave no JSON"))?;
            let pid = jstr(&site, &["podcast", "id"]).ok_or_else(|| ExtractError::unavailable("Simplecast: no podcast on this site"))?;
            let title = jstr(&site, &["podcast", "title"]);
            let mut entries = Vec::new();
            let mut next = Some(format!("{API}/podcasts/{pid}/episodes?limit=100"));
            let mut pages = 0;
            while let Some(u) = next.take() {
                pages += 1;
                let d = http.get_json(&u, &[]).await.map_err(err)?;
                for e in d["collection"].as_array().into_iter().flatten() {
                    let Some(id) = jstr(e, &["id"]) else { continue };
                    entries.push(Entry {
                        url: format!("{API}/episodes/{id}"),
                        id: Some(id),
                        title: jstr(e, &["title"]).map(|t| t.trim().to_string()),
                        duration: jnum(e, &["duration"]),
                        uploader: title.clone(),
                    });
                }
                next = jstr(&d, &["pages", "next", "href"]).or_else(|| jstr(&d, &["pages", "next"])).filter(|n| n.starts_with("http") && pages < 100);
            }
            Ok(Extracted::Playlist(Playlist {
                id: pid.clone(),
                title: title.clone().unwrap_or(pid),
                extractor: "simplecast:podcast".into(),
                webpage_url: clean.to_string(),
                uploader: title,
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
        let id = "b6dc49a2-9404-4853-9aa9-9cfc097be876";
        assert_eq!(kind(&format!("https://api.simplecast.com/episodes/{id}")), Some(Kind::Id(id.into())));
        assert_eq!(kind(&format!("https://player.simplecast.com/{id}")), Some(Kind::Id(id.into())));
        assert_eq!(kind("https://the-re-bind-io-podcast.simplecast.com/episodes/errant-signal-chris-franklin-new-wave-video-essays"), Some(Kind::Page));
        assert_eq!(kind("https://the-re-bind-io-podcast.simplecast.com"), Some(Kind::Podcast));
        assert_eq!(kind("https://the-re-bind-io-podcast.simplecast.com/episodes"), Some(Kind::Podcast));
        assert_eq!(kind("https://cdn.simplecast.com/audio/x.mp3"), None);
        assert_eq!(kind("https://www.simplecast.com/"), None);
        assert_eq!(kind("https://api.simplecast.com/podcasts/x"), None);
    }

    #[test]
    fn parse() {
        let e = serde_json::json!({"id": "a", "title": " T ", "audio_file": {"url": "https://chtbl.com/track/X/cdn.simplecast.com/a.mp3", "size": 5},
            "published_at": "2020-02-06T00:57:55-08:00", "duration": 5343, "podcast": {"title": "Show"}});
        let m = episode(&e, None).unwrap();
        assert_eq!(m.title, "T");
        assert_eq!(m.formats[0].url, "https://cdn.simplecast.com/a.mp3");
        assert_eq!(m.formats[0].filesize, Some(5));
        assert_eq!(m.timestamp, Some(1580979475));
        assert_eq!(m.playlist.as_deref(), Some("Show"));
    }
}
