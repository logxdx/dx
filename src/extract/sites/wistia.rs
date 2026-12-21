//! Wistia (`fast.wistia.net/embed/iframe/<id>`, `.../embed/medias/<id>.json`, `<account>.wistia.com/medias/<id>`)
//! through the embed's media JSON: every transcoded MP4, the original upload, and captions. Pages that embed a Wistia
//! player (`wistia_async_<id>`) are sent here by the generic extractor.

use crate::extract::util::{host, jnum, jstr, ju64, path_parts, unsmuggle_referer};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle, Thumbnail};
use serde_json::Value;
use std::collections::BTreeMap;

pub fn matches(url: &str) -> bool {
    media_id(url).is_some()
}

fn media_id(url: &str) -> Option<String> {
    let h = host(url);
    if !(h.ends_with("wistia.net") || h.ends_with("wistia.com") || h == "wi.st" || h.ends_with(".wi.st")) {
        return None;
    }
    let p = path_parts(url);
    let i = p.iter().position(|s| s == "iframe" || s == "medias")?;
    if p[..i].iter().any(|s| s != "embed") {
        return None;
    }
    let id = p.get(i + 1)?.trim_end_matches(".json").trim_end_matches(".jsonp").to_string();
    (id.len() == 10 && id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())).then_some(id)
}

/// The formats, thumbnails and captions in a media JSON's `media` object.
fn parse(media: &Value) -> (Vec<Format>, Vec<Thumbnail>, BTreeMap<String, Vec<Subtitle>>) {
    let mut formats = Vec::new();
    let mut thumbs = Vec::new();
    for a in media["assets"].as_array().into_iter().flatten() {
        let Some(u) = jstr(a, &["url"]) else { continue };
        let t = jstr(a, &["type"]).unwrap_or_default();
        if a.get("status").and_then(Value::as_i64).is_some_and(|s| s != 2) || t == "preview" || t == "storyboard" {
            continue;
        }
        let (w, h) = (ju64(a, &["width"]).map(|x| x as u32), ju64(a, &["height"]).map(|x| x as u32));
        if t == "still" || t == "still_image" {
            thumbs.push(Thumbnail { url: u.replace(".bin", ".jpg"), width: w, height: h });
            continue;
        }
        let ext = jstr(a, &["ext"]).or_else(|| jstr(a, &["container"])).unwrap_or_else(|| "mp4".into());
        if ext == "m3u8" || t.starts_with("hls") {
            continue; // The same renditions are there as MP4 files.
        }
        let display = jstr(a, &["display_name"]).unwrap_or_default();
        let id = match t.strip_suffix("_video") {
            Some(base) if !display.is_empty() => format!("{base}-{display}"),
            _ => t.clone(),
        };
        let ext = if ext == "mov" { "mp4".to_string() } else { ext };
        let mut f = Format::http(&id, &u, &ext);
        f.tbr = jnum(a, &["bitrate"]).filter(|b| *b > 0.0);
        f.filesize = ju64(a, &["size"]).filter(|s| *s > 0);
        if display == "Audio" {
            f = f.audio_only("mp4a.40.2");
        } else {
            f.width = w;
            f.height = h;
            f.vcodec = jstr(a, &["codec"]);
        }
        if t == "original" {
            f.preference = Some(1);
        }
        formats.push(f);
    }
    let id = jstr(media, &["hashedId"]).unwrap_or_default();
    let mut subs: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for c in media["captions"].as_array().into_iter().flatten() {
        let Some(lang) = jstr(c, &["language"]) else { continue };
        let url = format!("https://fast.wistia.net/embed/captions/{id}.vtt?language={lang}");
        subs.entry(lang).or_default().push(Subtitle { url, ext: "vtt".into(), name: jstr(c, &["english_name"]) });
    }
    thumbs.sort_by_key(|t| t.width.unwrap_or(0));
    (formats, thumbs, subs)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (url, embedder) = unsmuggle_referer(url);
    let id = media_id(&url).ok_or_else(|| ExtractError::unsupported(&url))?;
    let api = format!("https://fast.wistia.net/embed/medias/{id}.json");
    let referer = embedder.unwrap_or_else(|| format!("https://fast.wistia.net/embed/iframe/{id}"));
    let d = http.get_json(&api, &[("Referer", &referer)]).await?;
    if d.get("error").is_some_and(|e| e.as_bool() != Some(false)) {
        return Err(ExtractError::unavailable("Wistia: media not found, private, or limited to the site that embeds it"));
    }
    let media = &d["media"];
    let protected = ["embed_options", "embedOptions"]
        .iter()
        .any(|k| jstr(media, &[k, "plugin", "passwordProtectedVideo", "on"]).as_deref() == Some("true"));
    if protected {
        return Err(ExtractError::login("Wistia: this video is password-protected"));
    }
    let (formats, thumbnails, subtitles) = parse(media);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Wistia has no playable file for this media"));
    }
    let ts = jnum(media, &["createdAt"]).map(|t| t as i64);
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(media, &["name"]).unwrap_or_else(|| id.clone()),
        extractor: "wistia".into(),
        webpage_url: format!("https://fast.wistia.net/embed/iframe/{id}"),
        description: jstr(media, &["seoDescription"]),
        duration: jnum(media, &["duration"]),
        timestamp: ts,
        upload_date: ts.map(crate::extract::util::date_from_unix),
        view_count: ju64(media, &["stats", "pageLoadCount"]),
        thumbnail: thumbnails.last().map(|t| t.url.clone()),
        thumbnails,
        formats,
        subtitles,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ids_and_assets() {
        assert_eq!(media_id("https://fast.wistia.net/embed/iframe/lerfe4f796?videoFoam=true").as_deref(), Some("lerfe4f796"));
        assert_eq!(media_id("http://fast.wistia.com/embed/medias/sh7fpupwlt.json").as_deref(), Some("sh7fpupwlt"));
        assert_eq!(media_id("https://acme.wistia.com/medias/sh7fpupwlt").as_deref(), Some("sh7fpupwlt"));
        assert_eq!(media_id("https://wistia.com/learn/marketing"), None);
        let m = json!({"hashedId":"lerfe4f796","assets":[
            {"type":"original","url":"https://e/d/0.bin","width":1884,"height":1060,"size":17304344,"bitrate":11963,"status":2},
            {"type":"hd_mp4_video","display_name":"720p","ext":"mp4","container":"mp4","codec":"h264","url":"https://e/d/1.bin","width":1280,"height":720},
            {"type":"storyboard","url":"https://e/d/2.bin"},
            {"type":"still_image","url":"https://e/d/3.bin","width":1884}],
            "captions":[{"language":"eng","english_name":"English"}]});
        let (f, t, s) = parse(&m);
        assert_eq!(f.len(), 2);
        assert_eq!(f[1].format_id, "hd_mp4-720p");
        assert_eq!((f[1].url.as_str(), f[1].ext.as_str()), ("https://e/d/1.bin", "mp4"));
        assert_eq!(f[0].preference, Some(1));
        assert_eq!(t[0].url, "https://e/d/3.jpg");
        assert!(s["eng"][0].url.ends_with("lerfe4f796.vtt?language=eng"));
    }
}
