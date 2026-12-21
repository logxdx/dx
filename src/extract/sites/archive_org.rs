//! Internet Archive items (`archive.org/details/<id>[/<file>]`, `/embed/<id>`) through the metadata API. An item with
//! one video is that video (its original and the Archive's derived copies as formats); an item of several tracks or
//! videos is a playlist of them.

use crate::extract::util::{date_from_iso, enc, host, jstr, path_parts, url_ext};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;

const VIDEO: &[&str] = &["mp4", "webm", "ogv", "mkv", "mov", "avi", "mpeg", "mpg", "m4v"];
const AUDIO: &[&str] = &["mp3", "ogg", "flac", "m4a", "opus", "wav", "aiff"];

pub fn matches(url: &str) -> bool {
    item(url).is_some()
}

/// The item id and the file inside it, if the link names one.
fn item(url: &str) -> Option<(String, Option<String>)> {
    if host(url) != "archive.org" {
        return None;
    }
    let p = path_parts(url);
    if !matches!(p.first().map(String::as_str), Some("details" | "embed")) {
        return None;
    }
    let id = p.get(1)?.clone();
    let file = (p.len() > 2).then(|| {
        p[2..].iter().map(|s| url::form_urlencoded::parse(format!("x={s}").as_bytes()).next().map(|(_, v)| v.into_owned()).unwrap_or_default()).collect::<Vec<_>>().join("/")
    });
    Some((id, file))
}

fn first(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Array(a) => a.first().and_then(|x| x.as_str()).map(str::to_string),
        _ => None,
    }
}

fn media_ext(name: &str) -> Option<String> {
    let e = url_ext(&format!("https://x/{}", enc(name).replace("%2F", "/")))?;
    (VIDEO.contains(&e.as_str()) || AUDIO.contains(&e.as_str())).then_some(e)
}

fn format_for(id: &str, f: &Value) -> Option<Format> {
    let name = jstr(f, &["name"])?;
    let ext = media_ext(&name)?;
    let link = format!("https://archive.org/download/{id}/{}", name.split('/').map(enc).collect::<Vec<_>>().join("/").replace('+', "%20"));
    let mut fm = Format::http(&name, &link, &ext);
    fm.filesize = jstr(f, &["size"]).and_then(|s| s.parse().ok());
    fm.width = jstr(f, &["width"]).and_then(|s| s.parse().ok());
    fm.height = jstr(f, &["height"]).and_then(|s| s.parse().ok());
    fm.format_note = jstr(f, &["format"]);
    fm.preference = Some(if jstr(f, &["source"]).as_deref() == Some("original") { 1 } else { 0 });
    if AUDIO.contains(&ext.as_str()) {
        fm = fm.audio_only(match ext.as_str() {
            "mp3" => "mp3",
            "ogg" | "opus" => "opus",
            "flac" => "flac",
            "m4a" => "aac",
            _ => "unknown",
        });
    }
    Some(fm)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (id, file) = item(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let d: Value = http.get_json(&format!("https://archive.org/metadata/{id}"), &[]).await?;
    if d.get("metadata").is_none() {
        return Err(ExtractError::unavailable(format!("archive.org has no item {id}")));
    }
    if d["is_dark"].as_bool() == Some(true) {
        return Err(ExtractError::unavailable("this archive.org item is not public"));
    }
    let md = &d["metadata"];
    let files: Vec<&Value> = d["files"].as_array().map(|a| a.iter().collect()).unwrap_or_default();
    let title = md.get("title").and_then(first).unwrap_or_else(|| id.clone());
    let base = |m: Media| Media {
        extractor: "archive.org".into(),
        uploader: md.get("creator").and_then(first),
        upload_date: md.get("date").and_then(first).or_else(|| md.get("publicdate").and_then(first)).and_then(|d| date_from_iso(&d)),
        description: md.get("description").and_then(first),
        thumbnail: Some(format!("https://archive.org/services/img/{id}")),
        tags: md.get("subject").map(|s| match s {
            Value::Array(a) => a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect(),
            Value::String(s) => s.split(';').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect(),
            _ => vec![],
        }).unwrap_or_default(),
        ..m
    };

    // The original media files, each with the copies derived from it.
    let originals: Vec<&Value> = files
        .iter()
        .copied()
        .filter(|f| jstr(f, &["source"]).as_deref() == Some("original"))
        .filter(|f| jstr(f, &["name"]).is_some_and(|n| media_ext(&n).is_some()))
        .collect();
    let group = |orig: &str| -> Vec<Format> {
        files
            .iter()
            .filter(|f| jstr(f, &["name"]).as_deref() == Some(orig) || jstr(f, &["original"]).as_deref() == Some(orig))
            .filter_map(|f| format_for(&id, f))
            .collect()
    };

    if let Some(name) = file {
        let formats = group(&name);
        if formats.is_empty() {
            return Err(ExtractError::unavailable(format!("{name} is not a media file of archive.org item {id}")));
        }
        let f = files.iter().find(|f| jstr(f, &["name"]).as_deref() == Some(name.as_str()));
        let track_title = f.and_then(|f| jstr(f, &["title"])).unwrap_or_else(|| name.rsplit('/').next().unwrap_or(&name).to_string());
        return Ok(Extracted::Video(base(Media {
            id: format!("{id}/{name}"),
            title: track_title,
            webpage_url: format!("https://archive.org/details/{id}/{}", enc(&name)),
            duration: f.and_then(|f| jstr(f, &["length"])).and_then(|l| crate::extract::util::parse_duration(&l)),
            formats,
            ..Default::default()
        })));
    }
    match originals.len() {
        0 => Err(ExtractError::unavailable(format!("archive.org item {id} has no audio or video"))),
        1 => {
            let name = jstr(originals[0], &["name"]).unwrap_or_default();
            Ok(Extracted::Video(base(Media {
                id: id.clone(),
                title,
                webpage_url: format!("https://archive.org/details/{id}"),
                duration: jstr(originals[0], &["length"]).and_then(|l| crate::extract::util::parse_duration(&l)),
                formats: group(&name),
                ..Default::default()
            })))
        }
        _ => Ok(Extracted::Playlist(Playlist {
            id: id.clone(),
            title,
            extractor: "archive.org".into(),
            webpage_url: format!("https://archive.org/details/{id}"),
            uploader: md.get("creator").and_then(first),
            entries: originals
                .iter()
                .filter_map(|f| {
                    let name = jstr(f, &["name"])?;
                    Some(Entry {
                        url: format!("https://archive.org/details/{id}/{}", name.split('/').map(enc).collect::<Vec<_>>().join("/")),
                        id: Some(format!("{id}/{name}")),
                        title: jstr(f, &["title"]).or(Some(name)),
                        duration: jstr(f, &["length"]).and_then(|l| crate::extract::util::parse_duration(&l)),
                        uploader: None,
                    })
                })
                .collect(),
        })),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn items() {
        assert_eq!(super::item("https://archive.org/details/Cops1922"), Some(("Cops1922".into(), None)));
        assert_eq!(super::item("https://archive.org/details/x/a%20b.mp3"), Some(("x".into(), Some("a b.mp3".into()))));
        assert_eq!(super::item("https://archive.org/search?q=x"), None);
    }
}
