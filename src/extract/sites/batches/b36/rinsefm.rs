//! Rinse FM (yt-dlp's RinseFM, RinseFMArtistPlaylist): an episode (`rinse.fm/episodes/<slug>`) is one MP3 replay
//! named by the site's query API; a show (`rinse.fm/shows/<slug>`) lists its episodes that have an audio replay.
//! Replay file names often carry the bitrate (`...(320).mp3`), which becomes the format's `abr`.

use super::common::{audio_codec, re, search};
use crate::extract::util::{date_from_unix, jstr, unix_from_iso, url_ext};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;
use std::sync::OnceLock;

const API: &str = "https://rinse.fm/api/query/v1";

enum Page {
    Episode(String),
    Show(String),
}

fn page(url: &str) -> Option<Page> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"^https?://(?:www\.)?rinse\.fm/(episodes|shows)/([^/?#]+)").captures(url)?;
    Some(if &c[1] == "episodes" { Page::Episode(c[2].to_string()) } else { Page::Show(c[2].to_string()) })
}

pub fn matches(url: &str) -> bool {
    page(url).is_some()
}

const AUDIO_EXTS: [&str; 10] = ["mp3", "m4a", "aac", "ogg", "oga", "opus", "flac", "wav", "weba", "mka"];

fn audio_format(file: &str) -> Format {
    let ext = url_ext(file).unwrap_or_else(|| "mp3".into());
    let mut f = Format::http(&ext, file, &ext).audio_only(audio_codec(&ext).unwrap_or(&ext));
    f.abr = search(file, &[r"\((\d{2,3})\)\.\w+$", r"[_-](\d{2,3})k?bps\b"]).and_then(|b| b.parse().ok());
    f
}

fn media(e: &Value, url: &str) -> Result<Media> {
    let file = jstr(e, &["fileUrl"]).filter(|u| u.starts_with("http")).ok_or_else(|| ExtractError::unavailable("Rinse FM: this episode has no replay"))?;
    let ts = jstr(e, &["episodeDate"]).and_then(|d| unix_from_iso(&d));
    let id = jstr(e, &["id"]).unwrap_or_default();
    Ok(Media {
        title: jstr(e, &["title"]).unwrap_or_else(|| id.clone()),
        id,
        extractor: "RinseFM".into(),
        webpage_url: jstr(e, &["slug"]).map(|s| format!("https://rinse.fm/episodes/{s}")).unwrap_or_else(|| url.to_string()),
        description: jstr(e, &["extract"]),
        thumbnail: jstr(e, &["featuredImage", "0", "filename"]).map(|f| format!("https://rinse.imgix.net/media/{f}")),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        formats: vec![audio_format(&file)],
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match page(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Page::Episode(slug) => {
            let v = http.get_json(&format!("{API}/episodes/{slug}"), &[]).await?;
            Ok(Extracted::Video(media(&v["entry"], url)?))
        }
        Page::Show(slug) => {
            let v = http.get_json(&format!("{API}/shows/{slug}"), &[]).await?;
            let entries = v["episodes"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|e| jstr(e, &["fileUrl"]).and_then(|u| url_ext(&u)).is_some_and(|x| AUDIO_EXTS.contains(&x.as_str())))
                .filter_map(|e| {
                    Some(Entry {
                        url: format!("https://rinse.fm/episodes/{}", jstr(e, &["slug"])?),
                        id: jstr(e, &["id"]),
                        title: jstr(e, &["title"]),
                        duration: None,
                        uploader: None,
                    })
                })
                .collect();
            Ok(Extracted::Playlist(Playlist {
                title: jstr(&v, &["entry", "title"]).unwrap_or_else(|| slug.clone()),
                id: slug,
                extractor: "RinseFMArtistPlaylist".into(),
                webpage_url: url.to_string(),
                uploader: None,
                entries,
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_formats() {
        assert!(matches!(page("https://rinse.fm/episodes/club-glow-15-12-2023-2000/"), Some(Page::Episode(s)) if s == "club-glow-15-12-2023-2000"));
        assert!(matches!(page("https://www.rinse.fm/shows/esk"), Some(Page::Show(s)) if s == "esk"));
        assert!(page("https://rinse.fm/schedule").is_none());
        let f = audio_format("https://replay.rinse.fm/france/resourcesavecTommyKid131226(320).mp3");
        assert_eq!((f.abr, f.acodec.as_deref(), f.vcodec.as_deref()), (Some(320.0), Some("mp3"), Some("none")));
        assert_eq!(audio_format("https://replay.rinse.fm/uk/ClubGlow151223.mp3").abr, None);
        let e = serde_json::json!({"id":"1536535","slug":"club-glow","title":"Club Glow","fileUrl":"https://replay.rinse.fm/uk/x.mp3",
            "episodeDate":"2023-12-15T00:00:00+00:00","featuredImage":[{"filename":"a.jpg"}]});
        let m = media(&e, "u").unwrap();
        assert_eq!((m.timestamp, m.upload_date.as_deref()), (Some(1702598400), Some("20231215")));
        assert_eq!(m.thumbnail.as_deref(), Some("https://rinse.imgix.net/media/a.jpg"));
    }
}
