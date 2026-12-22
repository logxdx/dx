//! NASA: the Image and Video Library (`images.nasa.gov/details/<nasa_id>`, `/details-<nasa_id>`), through its open
//! API (every rendition of a video or audio file, captions), and NASA+ videos (`plus.nasa.gov/video/<slug>`), whose
//! page names the HLS stream. Other nasa.gov pages mostly embed YouTube, which `generic` hands on.

use crate::extract::util::{date_from_unix, host, jstr, meta, parse_duration, path_parts, unix_from_iso, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

const API: &str = "https://images-api.nasa.gov";

#[derive(Debug, PartialEq)]
enum Target {
    Library(String),
    Plus(String),
}

fn target(url: &str) -> Option<Target> {
    let h = host(url);
    let p = path_parts(url);
    match h.as_str() {
        "images.nasa.gov" => {
            let id = match p.as_slice() {
                [d, id] if d == "details" => id.clone(),
                [d] if d.starts_with("details-") => d["details-".len()..].to_string(),
                _ => return None,
            };
            let id = id.strip_suffix(".html").unwrap_or(&id).to_string();
            let id = url::form_urlencoded::parse(format!("x={id}").as_bytes()).next().map(|(_, v)| v.into_owned()).unwrap_or(id);
            (!id.is_empty()).then_some(Target::Library(id))
        }
        "plus.nasa.gov" => match p.as_slice() {
            [v, slug] if v == "video" || v == "scheduled-video" => Some(Target::Plus(slug.clone())),
            _ => None,
        },
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    target(url).is_some()
}

/// The rendition a library file name ends in (`~orig.mp4` → `orig`).
fn rendition(href: &str) -> Option<(String, String)> {
    let file = href.rsplit('/').next()?.split('?').next()?;
    let (stem, ext) = file.rsplit_once('.')?;
    let (_, name) = stem.rsplit_once('~')?;
    Some((name.to_string(), ext.to_ascii_lowercase()))
}

/// The library's files as formats, best first, and its caption files.
fn library_files(hrefs: &[String], audio: bool) -> (Vec<Format>, Vec<Subtitle>) {
    let rank = |name: &str| match name {
        "orig" => 10,
        "large" => 8,
        "medium" => 6,
        "mobile" => 4,
        "small" => 2,
        "preview" => 0,
        n if n.ends_with('k') => n.trim_end_matches('k').parse::<i32>().map(|k| k / 64).unwrap_or(1),
        _ => 1,
    };
    let mut formats: Vec<Format> = Vec::new();
    let mut subs = Vec::new();
    for href in hrefs {
        let href = href.replacen("http://", "https://", 1).replace(' ', "%20");
        let ext = url_ext(&href).unwrap_or_default();
        if matches!(ext.as_str(), "vtt" | "srt") {
            if !subs.iter().any(|s: &Subtitle| s.url == href) {
                subs.push(Subtitle { url: href.clone(), ext: ext.clone(), name: None });
            }
            continue;
        }
        let Some((name, ext)) = rendition(&href) else { continue };
        let is_av = matches!(ext.as_str(), "mp4" | "mov" | "m4v" | "webm" | "mp3" | "m4a" | "wav" | "aac" | "flac" | "ogg");
        if !is_av || formats.iter().any(|f| f.url == href) {
            continue;
        }
        let mut f = Format::http(&format!("{name}-{ext}"), &href, &ext);
        if audio || matches!(ext.as_str(), "mp3" | "m4a" | "wav" | "aac" | "flac" | "ogg") {
            f = f.audio_only(&ext);
        }
        // The original is often a large edit master; mp4 plays everywhere.
        f.preference = Some(rank(&name) * 2 + if matches!(ext.as_str(), "mp4" | "mp3" | "m4a") { 1 } else { 0 });
        formats.push(f);
    }
    formats.sort_by_key(|f| -f.preference.unwrap_or(0));
    (formats, subs)
}

/// The duration exiftool reports (`0:48:22`, `0:52:46 (approx)`, `12.5 s`).
fn exif_duration(meta: &Value) -> Option<f64> {
    ["QuickTime:Duration", "Composite:Duration", "MPEG:Duration", "RIFF:Duration", "Matroska:Duration"].iter().find_map(|k| {
        let s = meta[*k].as_str()?.trim_end_matches("(approx)").trim();
        match s.strip_suffix(" s") {
            Some(secs) => secs.trim().parse().ok(),
            None => parse_duration(s),
        }
        .filter(|d: &f64| *d > 0.0)
    })
}

fn plus_stream(html: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"data-video-url="(https://[^"]+\.m3u8[^"]*)""#).expect("valid regex"));
    Some(crate::extract::util::html_unescape(&re.captures(html)?[1]))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match target(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Target::Library(id) => {
            // Library ids may have spaces, which go into the path as %20.
            let enc = crate::extract::util::enc(&id).replace('+', "%20");
            let search = http.get_json(&format!("{API}/search?nasa_id={enc}"), &[]).await?;
            let item = &search["collection"]["items"][0];
            let data = &item["data"][0];
            if !data.is_object() {
                return Err(ExtractError::unavailable(format!("NASA: no library item {id}")));
            }
            let kind = jstr(data, &["media_type"]).unwrap_or_default();
            if kind == "image" {
                return Err(ExtractError::unavailable(format!("NASA: {id} is a still image, not a video or audio file")));
            }
            let asset = http.get_json(&format!("{API}/asset/{enc}"), &[]).await?;
            let hrefs: Vec<String> = asset["collection"]["items"].as_array().into_iter().flatten().filter_map(|i| jstr(i, &["href"])).collect();
            let (formats, subs) = library_files(&hrefs, kind == "audio");
            if formats.is_empty() {
                return Err(ExtractError::unavailable(format!("NASA: {id} has no video or audio file")));
            }
            let ts = jstr(data, &["date_created"]).and_then(|d| unix_from_iso(&d));
            // The file's technical metadata (exiftool's) has its length.
            let duration = match hrefs.iter().find(|h| h.ends_with("/metadata.json")) {
                Some(m) => http.get_json(&m.replacen("http://", "https://", 1), &[]).await.ok().and_then(|d| exif_duration(&d)),
                None => None,
            };
            let thumb = item["links"].as_array().into_iter().flatten().find(|l| l["rel"] == "preview").and_then(|l| jstr(l, &["href"]));
            let mut subtitles = BTreeMap::new();
            if !subs.is_empty() {
                subtitles.insert("en".to_string(), subs);
            }
            Ok(Extracted::Video(Media {
                id: id.clone(),
                title: jstr(data, &["title"]).unwrap_or_else(|| id.clone()),
                extractor: "nasa:library".into(),
                webpage_url: format!("https://images.nasa.gov/details/{enc}"),
                uploader: jstr(data, &["photographer"]).or_else(|| jstr(data, &["secondary_creator"])),
                channel: jstr(data, &["center"]),
                description: jstr(data, &["description"]).or_else(|| jstr(data, &["description_508"])),
                timestamp: ts,
                upload_date: ts.map(date_from_unix),
                duration,
                thumbnail: thumb,
                tags: data["keywords"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect(),
                formats,
                subtitles,
                ..Default::default()
            }))
        }
        Target::Plus(slug) => {
            let page = format!("https://plus.nasa.gov/video/{slug}/");
            let (_, html) = http.get_text(&page, &[]).await?;
            let m3u8 = plus_stream(&html).ok_or_else(|| ExtractError::unavailable("NASA+: this page has no video stream (a live event may not have started)"))?;
            let title = meta(&html, &["og:title"]).map(|t| t.trim_end_matches(" - NASA+").trim().to_string()).unwrap_or_else(|| slug.clone());
            Ok(Extracted::Video(Media {
                id: slug.clone(),
                title,
                extractor: "nasa:plus".into(),
                webpage_url: page,
                uploader: Some("NASA".into()),
                description: meta(&html, &["og:description", "description"]),
                thumbnail: meta(&html, &["og:image"]),
                formats: vec![Format::hls("hls", &m3u8)],
                ..Default::default()
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets() {
        assert_eq!(target("https://images.nasa.gov/details/KSC-19690716-MH-NAS01-0001"), Some(Target::Library("KSC-19690716-MH-NAS01-0001".into())));
        assert_eq!(target("https://images.nasa.gov/details-jsc2015m000146.html"), Some(Target::Library("jsc2015m000146".into())));
        assert_eq!(target("https://plus.nasa.gov/video/apollo-13-home-safe/"), Some(Target::Plus("apollo-13-home-safe".into())));
        assert_eq!(target("https://images.nasa.gov/search?q=moon"), None);
        assert_eq!(target("https://www.nasa.gov/image-detail/x/"), None);
    }

    #[test]
    fn library_renditions() {
        let base = "http://images-assets.nasa.gov/video/X/X";
        let hrefs: Vec<String> = ["~orig.mp4", ".vtt", "~mobile.mp4", "~preview.mp4", "~small.mp4", "~large.mp4", "~thumb.jpg", "~orig.mp4"]
            .iter()
            .map(|s| format!("{base}{s}"))
            .chain(std::iter::once("http://images-assets.nasa.gov/video/X/metadata.json".to_string()))
            .collect();
        let (f, s) = library_files(&hrefs, false);
        assert_eq!(f.iter().map(|f| f.format_id.as_str()).collect::<Vec<_>>(), ["orig-mp4", "large-mp4", "mobile-mp4", "small-mp4", "preview-mp4"]);
        assert!(f[0].url.starts_with("https://"));
        assert_eq!(s.len(), 1);
        let (a, _) = library_files(&[format!("{base}~orig.wav"), format!("{base}~128k.mp3")], true);
        assert!(a.iter().all(|f| f.is_audio_only()));
    }

    #[test]
    fn exif() {
        assert_eq!(exif_duration(&serde_json::json!({"QuickTime:Duration": "0:48:22"})), Some(2902.0));
        assert_eq!(exif_duration(&serde_json::json!({"Composite:Duration": "0:52:46 (approx)"})), Some(3166.0));
        assert_eq!(exif_duration(&serde_json::json!({"QuickTime:Duration": "12.5 s"})), Some(12.5));
        assert_eq!(exif_duration(&serde_json::json!({"QuickTime:Duration": "0 s"})), None);
    }

    #[test]
    fn plus_page() {
        let html = r#"<div data-video-type="application/x-mpegURL" data-video-url="https://nasaplus.akamaized.net/output/13345.m3u8"></div>"#;
        assert_eq!(plus_stream(html).as_deref(), Some("https://nasaplus.akamaized.net/output/13345.m3u8"));
    }
}
