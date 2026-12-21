//! JW Player's hosted platform (`cdn.jwplayer.com/v2/media/<id>`, `content.jwplatform.com/players/<id>-<player>.js`
//! and the other links a JW embed uses), through the public media feed: an HLS ladder, MP4/WebM/AAC renditions and
//! captions. Pages that embed a JW player are sent here by the generic extractor.

use crate::extract::util::{date_from_unix, host, jnum, jstr, ju64, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle, Thumbnail};
use serde_json::Value;
use std::collections::BTreeMap;

pub fn matches(url: &str) -> bool {
    media_id(url).is_some()
}

fn is_id(s: &str) -> bool {
    s.len() == 8 && s.chars().all(|c| c.is_ascii_alphanumeric())
}

fn media_id(url: &str) -> Option<String> {
    let h = host(url);
    if !matches!(h.as_str(), "cdn.jwplayer.com" | "content.jwplatform.com" | "ssl.jwplatform.com" | "jwplatform.com") {
        return None;
    }
    let p = path_parts(url);
    let last = match p.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["v2", "media", id, ..] => id.to_string(),
        ["players" | "previews" | "videos" | "manifests" | "jw6", id, ..] => id.to_string(),
        _ => return None,
    };
    // `players/<media>-<player>.js`, `manifests/<media>.m3u8`.
    let id = last.split(['-', '.']).next().unwrap_or("").to_string();
    is_id(&id).then_some(id)
}

/// A JW feed item (one entry of the feed's `playlist`) as a video.
pub fn media_from_item(item: &Value, extractor: &str, webpage_url: &str) -> Result<Media> {
    let id = jstr(item, &["mediaid"]).unwrap_or_else(|| "video".into());
    let mut formats = Vec::new();
    let mut drm = false;
    for s in item["sources"].as_array().into_iter().flatten() {
        let Some(file) = jstr(s, &["file"]) else { continue };
        if s.get("drm").is_some() {
            drm = true;
            continue;
        }
        let t = jstr(s, &["type"]).unwrap_or_default();
        if t.contains("mpegurl") || file.contains(".m3u8") {
            formats.push(Format::hls("hls", &file));
        } else if t.contains("dash") || file.contains(".mpd") {
            formats.push(Format::dash("dash", &file));
        } else {
            let ext = crate::extract::util::url_ext(&file)
                .filter(|e| matches!(e.as_str(), "mp4" | "m4a" | "webm" | "mov" | "flv" | "mp3" | "aac" | "ogg"))
                .unwrap_or_else(|| crate::extract::util::mime_ext(&t).unwrap_or("mp4").to_string());
            let label = jstr(s, &["label"]).unwrap_or_default();
            let mut f = Format::http(&format!("{}-{}", ext, label.replace(' ', "_")).trim_end_matches('-').to_string(), &file, &ext);
            // "Passthrough" is the uploaded original, with odd metadata; the transcodes are what JW serves.
            if label == "Passthrough" {
                f.preference = Some(-1);
            }
            f.width = ju64(s, &["width"]).map(|x| x as u32);
            f.height = ju64(s, &["height"]).map(|x| x as u32);
            f.tbr = jnum(s, &["bitrate"]).map(|b| b / 1000.0);
            f.fps = jnum(s, &["framerate"]);
            f.filesize = ju64(s, &["filesize"]);
            if t.starts_with("audio/") {
                f = f.audio_only("mp4a.40.2");
            }
            formats.push(f);
        }
    }
    if formats.is_empty() {
        return Err(if drm { ExtractError::drm("JW Player") } else { ExtractError::unavailable("JW Player has no playable source for this media") });
    }
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for t in item["tracks"].as_array().into_iter().flatten() {
        if !matches!(jstr(t, &["kind"]).as_deref(), Some("captions" | "subtitles")) {
            continue;
        }
        let Some(file) = jstr(t, &["file"]) else { continue };
        let label = jstr(t, &["label"]);
        let lang = jstr(t, &["language"]).or_else(|| label.clone()).unwrap_or_else(|| "und".into());
        let ext = crate::extract::util::url_ext(&file).unwrap_or_else(|| "vtt".into());
        subtitles.entry(lang).or_default().push(Subtitle { url: file, ext, name: label });
    }
    let thumbnails: Vec<Thumbnail> = item["images"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|i| jstr(i, &["type"]).is_none_or(|t| t.starts_with("image/")))
        .filter_map(|i| Some(Thumbnail { url: jstr(i, &["src"])?, width: ju64(i, &["width"]).map(|x| x as u32), height: None }))
        .collect();
    let ts = jnum(item, &["pubdate"]).map(|t| t as i64);
    Ok(Media {
        id: id.clone(),
        title: jstr(item, &["title"]).unwrap_or_else(|| id.clone()),
        extractor: extractor.into(),
        webpage_url: webpage_url.into(),
        description: jstr(item, &["description"]),
        duration: jnum(item, &["duration"]).filter(|d| *d > 0.0),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        tags: jstr(item, &["tags"]).map(|t| t.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()).unwrap_or_default(),
        thumbnail: jstr(item, &["image"]).or_else(|| thumbnails.last().map(|t| t.url.clone())),
        thumbnails,
        formats,
        subtitles,
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = media_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let feed = http.get_json(&format!("https://cdn.jwplayer.com/v2/media/{id}"), &[]).await.map_err(|e| {
        if e.code == "HTTP_FORBIDDEN" {
            ExtractError::login("JW Player: this media only plays with a signed link from the page that embeds it")
        } else {
            e
        }
    })?;
    let item = feed["playlist"].as_array().and_then(|a| a.first()).ok_or_else(|| ExtractError::unavailable("JW Player: media not found"))?;
    let page = format!("https://cdn.jwplayer.com/v2/media/{id}");
    Ok(Extracted::Video(media_from_item(item, "jwplatform", &page)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ids_and_feed_items() {
        assert_eq!(media_id("https://cdn.jwplayer.com/v2/media/nPripu9l").as_deref(), Some("nPripu9l"));
        assert_eq!(media_id("https://content.jwplatform.com/players/nPripu9l-ALJ3XQCI.js").as_deref(), Some("nPripu9l"));
        assert_eq!(media_id("https://cdn.jwplayer.com/manifests/nPripu9l.m3u8").as_deref(), Some("nPripu9l"));
        assert_eq!(media_id("https://cdn.jwplayer.com/libraries/abcdefgh.js"), None);
        let item = json!({"mediaid":"nPripu9l","title":"Big Buck Bunny","duration":32,"pubdate":1227796140,"tags":"trailer, cc",
            "sources":[{"file":"https://cdn.jwplayer.com/manifests/nPripu9l.m3u8","type":"application/vnd.apple.mpegurl"},
                       {"file":"https://cdn.jwplayer.com/videos/nPripu9l-a.mp4","type":"video/mp4","height":270,"width":480,"label":"MP4 480px","bitrate":764256},
                       {"file":"https://cdn.jwplayer.com/videos/nPripu9l-b.m4a","type":"audio/mp4","label":"AAC Audio"}],
            "tracks":[{"file":"https://cdn.jwplayer.com/tracks/x.vtt","kind":"captions","label":"English"},{"file":"t.vtt","kind":"thumbnails"}]});
        let m = media_from_item(&item, "jwplatform", "u").unwrap();
        assert_eq!(m.formats.len(), 3);
        assert_eq!(m.formats[1].format_id, "mp4-MP4_480px");
        assert_eq!(m.formats[1].tbr, Some(764.256));
        assert!(m.formats[2].is_audio_only());
        assert_eq!(m.tags, vec!["trailer", "cc"]);
        assert_eq!(m.upload_date.as_deref(), Some("20081127"));
        assert_eq!(m.subtitles["English"][0].ext, "vtt");
        let drm = json!({"mediaid":"x","sources":[{"file":"a.mpd","drm":{"widevine":{}}}]});
        assert_eq!(media_from_item(&drm, "jwplatform", "u").unwrap_err().code, "DRM_PROTECTED");
    }
}
