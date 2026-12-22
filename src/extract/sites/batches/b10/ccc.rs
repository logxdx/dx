//! media.ccc.de talks (`media.ccc.de/v/<slug>`) and conferences (`media.ccc.de/c/<acronym>`) through the public API
//! (`api.media.ccc.de`), as yt-dlp's CCCIE and CCCPlaylistIE do. Every recording becomes a format: the video files
//! (H.264, WebM, AV1, in HD and SD) and the audio-only MP3/Opus files, each tagged with its language. A talk recorded
//! with translations has one file per language plus a multi-language file (`deu-eng-spa`, all audio tracks in one);
//! these stay apart as separate formats, and the original language's single-track files rank first.

use crate::extract::util::{date_from_unix, host, jnum, jstr, ju64, path_parts, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

const API: &str = "https://api.media.ccc.de/public";

#[derive(Debug, PartialEq)]
enum Kind {
    Talk(String),
    Conference(String),
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn kind(url: &str) -> Option<Kind> {
    if host(url) != "media.ccc.de" {
        return None;
    }
    match path_parts(url).as_slice() {
        [v, slug, ..] if v == "v" && !slug.contains('&') => Some(Kind::Talk(slug.clone())),
        [c, slug, ..] if c == "c" && !slug.contains('&') => Some(Kind::Conference(slug.clone())),
        _ => None,
    }
}

/// One format per recording; subtitles (SubRip files) apart.
fn formats(event: &Value) -> (Vec<Format>, BTreeMap<String, Vec<Subtitle>>) {
    let original = jstr(event, &["original_language"]);
    let mut out = Vec::new();
    let mut subs: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for r in event["recordings"].as_array().into_iter().flatten() {
        let Some(u) = jstr(r, &["recording_url"]) else { continue };
        let mime = jstr(r, &["mime_type"]).unwrap_or_default();
        let folder = jstr(r, &["folder"]).unwrap_or_default();
        let lang = jstr(r, &["language"]);
        if mime.contains("subrip") || mime.starts_with("text/") {
            subs.entry(lang.unwrap_or_else(|| "und".into())).or_default().push(Subtitle { url: u, ext: "srt".into(), name: None });
            continue;
        }
        if !(mime.starts_with("video/") || mime.starts_with("audio/")) {
            continue;
        }
        let id = [lang.clone(), (!folder.is_empty()).then(|| folder.clone())].into_iter().flatten().collect::<Vec<_>>().join("-");
        let ext = crate::extract::util::url_ext(&u).unwrap_or_else(|| if mime.starts_with("audio/") { "mp3".into() } else { "mp4".into() });
        let mut f = Format::http(if id.is_empty() { "recording" } else { &id }, &u, &ext);
        if mime.starts_with("audio/") {
            f = f.audio_only(if folder.starts_with("opus") { "opus" } else { "mp3" });
        } else {
            f.vcodec = Some(
                if folder.contains("h264") || mime == "video/mp4" {
                    "h264"
                } else if folder.starts_with("av1") || mime.contains("av01") {
                    "av01"
                } else {
                    "vp9"
                }
                .into(),
            );
            f.width = jnum(r, &["width"]).map(|x| x as u32).filter(|x| *x > 0);
            f.height = jnum(r, &["height"]).map(|x| x as u32).filter(|x| *x > 0);
        }
        f.filesize_approx = ju64(r, &["size"]).map(|mb| mb * 1024 * 1024);
        // The original language's own file first, then the all-languages file, then translations.
        f.preference = Some(match (&lang, &original) {
            (Some(l), Some(o)) if l == o => 1,
            (Some(l), _) if l.contains('-') => 0,
            (None, _) => 0,
            _ => -1,
        });
        f.format_note = lang.as_ref().filter(|l| l.contains('-')).map(|l| format!("audio tracks: {l}"));
        f.language = lang;
        out.push(f);
    }
    (out, subs)
}

/// The numeric event id a talk page names (`data-id="1839"`).
fn event_id(html: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"data-id=['"](\d+)['"]"#).unwrap());
    re.captures(html).map(|c| c[1].to_string())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Conference(acronym) => {
            let conf = http.get_json(&format!("{API}/conferences/{acronym}"), &[]).await.map_err(|e| match e.code {
                "NOT_FOUND" => ExtractError::unavailable(format!("media.ccc.de: no conference {acronym}")),
                _ => e,
            })?;
            let entries = conf["events"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|e| {
                    Some(Entry {
                        url: jstr(e, &["frontend_link"]).filter(|u| u.starts_with("http"))?,
                        id: jstr(e, &["guid"]),
                        title: jstr(e, &["title"]),
                        duration: jnum(e, &["length"]).filter(|d| *d > 0.0),
                        uploader: None,
                    })
                })
                .collect();
            Ok(Extracted::Playlist(Playlist {
                id: acronym.clone(),
                title: jstr(&conf, &["title"]).unwrap_or(acronym),
                extractor: "media.ccc.de:lists".into(),
                webpage_url: url.to_string(),
                uploader: None,
                entries,
            }))
        }
        Kind::Talk(slug) => {
            // The page names the numeric id yt-dlp uses; the API also answers to the slug.
            let id = match http.get_text(url, &[]).await {
                Ok((_, html)) => event_id(&html),
                Err(_) => None,
            };
            let key = id.clone().unwrap_or_else(|| slug.clone());
            let ev = http.get_json(&format!("{API}/events/{key}"), &[]).await.map_err(|e| match e.code {
                "NOT_FOUND" => ExtractError::unavailable(format!("media.ccc.de: no talk {slug}")),
                _ => e,
            })?;
            let (fmts, subtitles) = formats(&ev);
            if fmts.is_empty() {
                return Err(ExtractError::unavailable("media.ccc.de: this talk has no recordings yet"));
            }
            let ts = jstr(&ev, &["date"]).and_then(|d| unix_from_iso(&d));
            let persons: Vec<String> = ev["persons"].as_array().into_iter().flatten().filter_map(|p| p.as_str().map(str::to_string)).collect();
            Ok(Extracted::Video(Media {
                id: id.or_else(|| jstr(&ev, &["id"])).unwrap_or_else(|| slug.clone()),
                title: jstr(&ev, &["title"]).unwrap_or(slug.clone()),
                extractor: "media.ccc.de".into(),
                webpage_url: jstr(&ev, &["frontend_link"]).unwrap_or_else(|| format!("https://media.ccc.de/v/{slug}")),
                uploader: (!persons.is_empty()).then(|| persons.join(", ")),
                description: jstr(&ev, &["description"]),
                thumbnail: jstr(&ev, &["poster_url"]).or_else(|| jstr(&ev, &["thumb_url"])),
                timestamp: ts,
                upload_date: ts.map(date_from_unix),
                duration: jnum(&ev, &["length"]).filter(|d| *d > 0.0),
                view_count: ju64(&ev, &["view_count"]),
                tags: ev["tags"].as_array().into_iter().flatten().filter_map(|t| t.as_str().map(str::to_string)).collect(),
                formats: fmts,
                subtitles,
                ..Default::default()
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links() {
        assert_eq!(
            kind("https://media.ccc.de/v/30C3_-_5443_-_en_-_saal_g_-_201312281830_-_introduction_to_processor_design_-_byterazor#video"),
            Some(Kind::Talk("30C3_-_5443_-_en_-_saal_g_-_201312281830_-_introduction_to_processor_design_-_byterazor".into()))
        );
        assert_eq!(kind("https://media.ccc.de/v/32c3-7368-shopshifting#download"), Some(Kind::Talk("32c3-7368-shopshifting".into())));
        assert_eq!(kind("https://media.ccc.de/c/DS2023"), Some(Kind::Conference("DS2023".into())));
        assert_eq!(kind("https://media.ccc.de/b/congress"), None);
        assert_eq!(event_id(r#"<div class="player" data-id="1839">"#).as_deref(), Some("1839"));
    }

    #[test]
    fn recordings() {
        let ev = json!({"original_language": "deu", "recordings": [
            {"mime_type": "video/mp4", "folder": "h264-hd", "language": "deu", "width": 1920, "height": 1080, "size": 510, "recording_url": "https://cdn.media.ccc.de/a-deu.mp4"},
            {"mime_type": "video/mp4", "folder": "h264-hd", "language": "eng", "width": 1920, "height": 1080, "size": 509, "recording_url": "https://cdn.media.ccc.de/a-eng.mp4"},
            {"mime_type": "video/webm", "folder": "webm-hd", "language": "deu-eng-spa", "width": 1920, "height": 1080, "size": 648, "recording_url": "https://cdn.media.ccc.de/a.webm"},
            {"mime_type": "audio/opus", "folder": "opus", "language": "deu", "width": 0, "height": 0, "size": 36, "recording_url": "https://cdn.media.ccc.de/a.opus"},
            {"mime_type": "application/x-subrip", "folder": "", "language": "eng", "recording_url": "https://cdn.media.ccc.de/a.srt"}]});
        let (f, subs) = formats(&ev);
        assert_eq!(f.len(), 4);
        assert_eq!(f[0].format_id, "deu-h264-hd");
        assert_eq!(f[0].preference, Some(1));
        assert_eq!(f[1].preference, Some(-1));
        assert_eq!(f[2].language.as_deref(), Some("deu-eng-spa"));
        assert!(f[3].is_audio_only());
        assert_eq!(f[3].height, None);
        assert_eq!(subs["eng"].len(), 1);
    }
}
