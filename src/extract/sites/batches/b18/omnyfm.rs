//! Omny.fm podcasts, as yt-dlp's Omnyfm extractors: a clip (`omny.fm/shows/<show>/<clip>[/embed]`) from the page's
//! Next.js data, a playlist (`omny.fm/shows/<show>/playlists/<playlist>`, or all of a show's playlists with no
//! `<playlist>`) and a show's clips (`omny.fm/shows/<show>`) through api.omny.fm.

use super::common::{audio_format, clean_html, clean_podcast_url, media, next_data};
use crate::extract::util::{date_from_unix, host, jnum, jstr, ju64, parse_duration, path_parts, unix_from_iso};
use crate::extract::{Chapter, Entry, ExtractError, Extracted, Http, Media, Playlist, Result};
use serde_json::Value;

const API: &str = "https://api.omny.fm";

#[derive(Debug, PartialEq)]
enum Kind {
    Clip(String, String),
    Playlist(String, Option<String>),
    Show(String),
}

fn kind(url: &str) -> Option<Kind> {
    if host(url) != "omny.fm" {
        return None;
    }
    let p = path_parts(url);
    let p: Vec<&str> = p.iter().map(String::as_str).collect();
    let word = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '-');
    match p.as_slice() {
        ["shows", show] if word(show) => Some(Kind::Show(show.to_string())),
        ["shows", show, "playlists"] | ["shows", show, "playlists", "embed"] if word(show) => Some(Kind::Playlist(show.to_string(), None)),
        ["shows", show, "playlists", pl] | ["shows", show, "playlists", pl, "embed"] if word(show) && word(pl) => {
            Some(Kind::Playlist(show.to_string(), Some(pl.to_string())))
        }
        ["shows", show, clip] | ["shows", show, clip, "embed"] if word(show) && word(clip) => Some(Kind::Clip(show.to_string(), clip.to_string())),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn clip_media(clip: &Value, show: &str, slug: &str) -> Result<Media> {
    let src = jstr(clip, &["AudioUrl"]).ok_or_else(|| ExtractError::unavailable("Omny gave no audio for this clip"))?;
    let page = jstr(clip, &["PublishedUrl"]).unwrap_or_else(|| format!("https://omny.fm/shows/{show}/{slug}"));
    let title = jstr(clip, &["Title"]).map(|t| clean_html(&t)).filter(|t| !t.is_empty()).unwrap_or_else(|| slug.to_string());
    let mut m = media("omnyfm", slug, &title, &page);
    let mut f = audio_format("mp3", &clean_podcast_url(&src), None);
    f.filesize = ju64(clip, &["PublishedAudioSizeInBytes"]);
    m.formats = vec![f];
    m.duration = jnum(clip, &["DurationSeconds"]);
    m.timestamp = jstr(clip, &["PublishedUtc"]).and_then(|t| unix_from_iso(&t));
    m.upload_date = m.timestamp.map(date_from_unix);
    m.description = jstr(clip, &["Description"]).filter(|d| !d.trim().is_empty());
    m.thumbnail = jstr(clip, &["ImageUrl"]);
    m.uploader = jstr(clip, &["Program", "Name"]).map(|t| clean_html(&t)).filter(|t| !t.is_empty());
    m.uploader_id = Some(show.to_string());
    let marks: Vec<(f64, String)> = clip["Chapters"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| Some((parse_duration(&jstr(c, &["Position"])?)?, clean_html(&jstr(c, &["Name"]).unwrap_or_default()))))
        .collect();
    let end = m.duration.unwrap_or(0.0);
    m.chapters = marks
        .iter()
        .enumerate()
        .map(|(i, (s, t))| Chapter { start_time: *s, end_time: marks.get(i + 1).map(|n| n.0).unwrap_or(end), title: t.clone() })
        .collect();
    Ok(m)
}

fn clip_entries(clips: &Value, show: &str, out: &mut Vec<Entry>) {
    for c in clips["Clips"].as_array().into_iter().flatten() {
        let Some(slug) = jstr(c, &["Slug"]) else { continue };
        out.push(Entry {
            url: format!("https://omny.fm/shows/{show}/{slug}"),
            id: Some(slug),
            title: jstr(c, &["Title"]).map(|t| clean_html(&t)),
            duration: jnum(c, &["DurationSeconds"]),
            uploader: None,
        });
    }
}

async fn page_props(http: &Http, url: &str) -> Result<Value> {
    let (_, html) = http.get_text(url, &[]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("Omny: no such show, playlist or clip"),
        _ => e,
    })?;
    let d = next_data(&html).ok_or_else(|| ExtractError::parse("Omny: the page has no Next.js data"))?;
    Ok(d["props"]["pageProps"].clone())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let k = kind(url).ok_or_else(|| ExtractError::unsupported(url))?;
    match k {
        Kind::Clip(show, slug) => {
            let props = page_props(http, &format!("https://omny.fm/shows/{show}/{slug}")).await?;
            let clip = &props["clip"];
            if !clip.is_object() {
                return Err(ExtractError::unavailable("Omny: this page has no clip"));
            }
            Ok(Extracted::Video(clip_media(clip, &show, &slug)?))
        }
        Kind::Playlist(show, None) => {
            let props = page_props(http, &format!("https://omny.fm/shows/{show}/playlists")).await?;
            let entries = props["playlistsWithClips"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|p| {
                    let slug = jstr(p, &["playlist", "Slug"])?;
                    Some(Entry {
                        url: format!("https://omny.fm/shows/{show}/playlists/{slug}"),
                        title: jstr(p, &["playlist", "Title"]).map(|t| clean_html(&t)),
                        id: Some(slug),
                        ..Default::default()
                    })
                })
                .collect();
            Ok(Extracted::Playlist(Playlist {
                id: show.clone(),
                title: jstr(&props, &["program", "Name"]).map(|t| clean_html(&t)).filter(|t| !t.is_empty()).unwrap_or(show.clone()),
                extractor: "omnyfm:playlist".into(),
                webpage_url: format!("https://omny.fm/shows/{show}/playlists"),
                uploader: jstr(&props, &["program", "Name"]),
                entries,
            }))
        }
        Kind::Playlist(show, Some(pl)) => {
            let props = page_props(http, &format!("https://omny.fm/shows/{show}/playlists/{pl}")).await?;
            let mut entries = Vec::new();
            let mut after: Option<String> = None;
            for _ in 0..500 {
                let mut u = format!("{API}/programs/{show}/playlists/{pl}/clips?direction=AfterExclusive&pageSize=100");
                if let Some(a) = &after {
                    u.push_str(&format!("&clipId={a}"));
                }
                let d = http.get_json(&u, &[]).await?;
                clip_entries(&d, &show, &mut entries);
                after = d["Clips"].as_array().and_then(|a| a.last()).and_then(|c| jstr(c, &["Id"]));
                if d["NextClipsAvailable"].as_bool() != Some(true) || after.is_none() {
                    break;
                }
            }
            Ok(Extracted::Playlist(Playlist {
                id: pl.clone(),
                title: jstr(&props, &["playlist", "Title"]).map(|t| clean_html(&t)).filter(|t| !t.is_empty()).unwrap_or(pl.clone()),
                extractor: "omnyfm:playlist".into(),
                webpage_url: format!("https://omny.fm/shows/{show}/playlists/{pl}"),
                uploader: None,
                entries,
            }))
        }
        Kind::Show(show) => {
            let props = page_props(http, &format!("https://omny.fm/shows/{show}")).await?;
            let prog = &props["program"];
            let (Some(org), Some(pid)) = (jstr(prog, &["OrganizationId"]), jstr(prog, &["Id"])) else {
                return Err(ExtractError::parse("Omny: the show page gave no program id"));
            };
            let name = jstr(prog, &["Name"]).map(|t| clean_html(&t)).filter(|t| !t.is_empty());
            let mut entries = Vec::new();
            let mut cursor: Option<String> = None;
            for _ in 0..500 {
                let mut u = format!("{API}/orgs/{org}/programs/{pid}/clips?pageSize=100");
                if let Some(c) = &cursor {
                    u.push_str(&format!("&cursor={c}"));
                }
                let d = http.get_json(&u, &[]).await?;
                let before = entries.len();
                clip_entries(&d, &show, &mut entries);
                cursor = jstr(&d, &["Cursor"]);
                if cursor.is_none() || entries.len() == before {
                    break;
                }
            }
            Ok(Extracted::Playlist(Playlist {
                id: show.clone(),
                title: name.clone().unwrap_or(show.clone()),
                extractor: "omnyfm:show".into(),
                webpage_url: format!("https://omny.fm/shows/{show}"),
                uploader: name,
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
        assert_eq!(kind("https://omny.fm/shows/sleep-hub/cannabinoids-and-sleep"), Some(Kind::Clip("sleep-hub".into(), "cannabinoids-and-sleep".into())));
        assert_eq!(kind("https://omny.fm/shows/the-origin-of-things/a-song-of-hope/embed"), Some(Kind::Clip("the-origin-of-things".into(), "a-song-of-hope".into())));
        assert_eq!(kind("https://omny.fm/shows/sleep-hub/playlists/sleep-talk"), Some(Kind::Playlist("sleep-hub".into(), Some("sleep-talk".into()))));
        assert_eq!(kind("https://omny.fm/shows/bayfm-program03/playlists"), Some(Kind::Playlist("bayfm-program03".into(), None)));
        assert_eq!(kind("https://omny.fm/shows/the-origin-of-things"), Some(Kind::Show("the-origin-of-things".into())));
        assert_eq!(kind("https://omny.fm/shows/the-origin-of-things/"), Some(Kind::Show("the-origin-of-things".into())));
        assert_eq!(kind("https://omny.fm/"), None);
        assert_eq!(kind("https://omny.fm/shows"), None);
    }

    #[test]
    fn parse() {
        let c = serde_json::json!({"Title": "Cannabinoids &amp; Sleep", "AudioUrl": "https://traffic.omny.fm/d/clips/a/audio.mp3",
            "DurationSeconds": 1840.274, "PublishedUtc": "2019-11-17T18:00:00Z", "Program": {"Name": "Sleep Talk"},
            "Chapters": [{"Name": "Intro", "Position": "00:00:00"}, {"Name": "Theme", "Position": "00:02:18"}]});
        let m = clip_media(&c, "sleep-hub", "x").unwrap();
        assert_eq!(m.title, "Cannabinoids & Sleep");
        assert_eq!(m.timestamp, Some(1574013600));
        assert!(m.formats[0].is_audio_only());
        assert_eq!(m.chapters.len(), 2);
        assert_eq!((m.chapters[1].start_time, m.chapters[0].end_time), (138.0, 138.0));
    }
}
