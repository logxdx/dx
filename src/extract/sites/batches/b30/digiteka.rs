//! Digiteka / Ultimedia (`ultimedia.com/default/index/videogeneric/id/<id>`, `.../videomusic/id/<id>`, player links
//! `ultimedia.com/deliver/generic/.../src/<id>`, the same on digiteka.net): the player's `getConf` answer gives the
//! HLS manifest and the MP4 files.

use crate::extract::util::{date_from_unix, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

/// One static player id that works for Ultimedia iframes (yt-dlp's `_IFRAME_MD_ID`).
const IFRAME_MD_ID: &str = "01836272";

fn video_id(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    if !matches!(u.host_str()?, "ultimedia.com" | "www.ultimedia.com" | "digiteka.net" | "www.digiteka.net") {
        return None;
    }
    let p = path_parts(url);
    let ok = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit() || c.is_ascii_lowercase() || c == '+');
    let id = match p.as_slice() {
        [d, i, v, k, id, ..] if d == "default" && i == "index" && matches!(v.as_str(), "videogeneric" | "videomusic") && k == "id" => id.clone(),
        [d, kind, rest @ ..] if d == "deliver" && matches!(kind.as_str(), "generic" | "musique") => {
            let i = rest.iter().position(|s| s == "src" || s == "article")?;
            rest.get(i + 1)?.clone()
        }
        _ => return None,
    };
    ok(&id).then_some(id)
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn formats(video: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    if let Some(u) = video["media_sources"]["hls"]["hls_auto"].as_str().filter(|u| u.starts_with("http")) {
        out.push(Format::hls("hls", u));
    }
    if let Some(m) = video["media_sources"]["mp4"].as_object() {
        for (id, u) in m {
            let Some(u) = u.as_str().filter(|u| u.starts_with("http")) else { continue };
            let mut f = Format::http(id, u, "mp4");
            f.height = id.rsplit_once('_').and_then(|(_, h)| h.parse().ok());
            out.push(f);
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let d = http.get_json(&format!("https://www.ultimedia.com/player/getConf/{IFRAME_MD_ID}/1/{id}"), &[]).await?;
    let video = &d["video"];
    if !video.is_object() {
        return Err(ExtractError::unavailable(format!("Digiteka: video {id} not found")));
    }
    let formats = formats(video);
    if formats.is_empty() {
        return Err(ExtractError::unavailable(format!("Digiteka: no stream for {id}")));
    }
    let ts = video["creationDate"].as_i64();
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: video["title"].as_str().map(str::to_string).unwrap_or(id),
        extractor: "Digiteka".into(),
        webpage_url: url.to_string(),
        description: video["description"].as_str().map(str::to_string).filter(|s| !s.is_empty()),
        thumbnail: video["image"].as_str().filter(|u| u.starts_with("http")).map(str::to_string),
        duration: video["duration"].as_f64(),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        uploader_id: video["ownerId"].as_str().map(str::to_string),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links_and_formats() {
        assert_eq!(video_id("https://www.ultimedia.com/default/index/videogeneric/id/3x5x55k").as_deref(), Some("3x5x55k"));
        assert_eq!(video_id("https://www.ultimedia.com/default/index/videomusic/id/xsd8kr").as_deref(), Some("xsd8kr"));
        assert_eq!(video_id("https://www.ultimedia.com/deliver/generic/iframe/mdtk/01601930/zone/1/src/qzvsl5").as_deref(), Some("qzvsl5"));
        assert_eq!(video_id("http://www.digiteka.net/deliver/musique/iframe/mdtk/1/article/xvpfp8").as_deref(), Some("xvpfp8"));
        assert!(!matches("https://www.ultimedia.com/"));
        let v = json!({"media_sources": {"hls": {"hls_auto": "https://a/manifest.m3u8"}, "mp4": {"mp4_480": "https://a/480.mp4", "mp4_720": ""}}});
        let f = formats(&v);
        assert_eq!(f.len(), 2);
        assert_eq!(f[1].height, Some(480));
    }
}
