//! Google Nest public cameras and clips (`video.nest.com/[embedded/]live/<token>`, `video.nest.com/[embedded/]clip/
//! <id>`) from the Dropcam API the page uses: a camera's live HLS stream, or a saved clip's MP4.

use crate::extract::util::{date_from_unix, enc, host, jnum, jstr, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};
use serde_json::Value;

#[derive(Debug, PartialEq)]
enum Kind {
    Live(String),
    Clip(String),
}

fn kind(url: &str) -> Option<Kind> {
    if host(url) != "video.nest.com" {
        return None;
    }
    let p = path_parts(url);
    let ps: Vec<&str> = p.iter().map(String::as_str).collect();
    let ps = if ps.first() == Some(&"embedded") { &ps[1..] } else { &ps[..] };
    let ok = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    match ps {
        ["live", id, ..] if ok(id) => Some(Kind::Live(id.to_string())),
        ["clip", id, ..] if ok(id) => Some(Kind::Clip(id.to_string())),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn first_item(r: &Value) -> Option<&Value> {
    r["items"].as_array()?.first()
}

fn live_media(item: &Value, id: &str, url: &str) -> Result<Media> {
    let (Some(uuid), Some(stream)) = (jstr(item, &["uuid"]), jstr(item, &["live_stream_host"])) else {
        return Err(ExtractError::unavailable("Nest: this camera is not streaming"));
    };
    let nonempty = |k: &str| jstr(item, &[k]).filter(|s| !s.trim().is_empty());
    let title = nonempty("title").or_else(|| nonempty("name")).or_else(|| nonempty("where")).unwrap_or(id.to_string());
    let thumb = jstr(item, &["nexus_api_nest_domain_host"]).map(|h| format!("https://{h}/get_image?uuid={}&public={}", enc(&uuid), enc(id)));
    let desc = jstr(item, &["description"]).filter(|d| d != "<null>" && !d.is_empty());
    Ok(Media {
        id: id.to_string(),
        title,
        extractor: "nest".into(),
        webpage_url: url.to_string(),
        description: desc,
        is_live: Some(true),
        thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), width: None, height: None }).collect(),
        thumbnail: thumb,
        formats: vec![Format::hls("hls", &format!("https://{stream}/nexus_aac/{uuid}/playlist.m3u8?public={}", enc(id)))],
        ..Default::default()
    })
}

fn clip_media(item: &Value, id: &str, url: &str) -> Result<Media> {
    let file = jstr(item, &["download_url"]).ok_or_else(|| ExtractError::unavailable("Nest: this clip has no file"))?;
    let ts = jnum(item, &["start_time"]);
    let thumb = jstr(item, &["thumbnail_url"]);
    Ok(Media {
        id: id.to_string(),
        title: jstr(item, &["title"]).filter(|t| !t.trim().is_empty()).unwrap_or_else(|| format!("NestClip video #{id}")),
        extractor: "NestClip".into(),
        webpage_url: url.to_string(),
        timestamp: ts.map(|t| t as i64),
        upload_date: ts.map(|t| date_from_unix(t as i64)),
        thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), width: None, height: None }).collect(),
        thumbnail: thumb,
        formats: vec![Format::http("http", &file, "mp4")],
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Live(id) => {
            let r = http.get_json(&format!("https://video.nest.com/api/dropcam/cameras.get_by_public_token?token={}", enc(&id)), &[]).await?;
            let item = first_item(&r).ok_or_else(|| ExtractError::unavailable("Nest: no such public camera"))?;
            if item["is_public"].as_bool() == Some(false) {
                return Err(ExtractError::login("Nest: this camera is private"));
            }
            Ok(Extracted::Video(live_media(item, &id, url)?))
        }
        Kind::Clip(id) => {
            let r = http.get_json(&format!("https://video.nest.com/api/dropcam/videos.get_by_filename?filename={}.mp4", enc(&id)), &[]).await?;
            let item = first_item(&r).ok_or_else(|| ExtractError::unavailable("Nest: no such clip"))?;
            Ok(Extracted::Video(clip_media(item, &id, url)?))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_items() {
        assert_eq!(kind("https://video.nest.com/embedded/live/4fvYdSo8AX?autoplay=0"), Some(Kind::Live("4fvYdSo8AX".into())));
        assert_eq!(kind("https://video.nest.com/live/4fvYdSo8AX"), Some(Kind::Live("4fvYdSo8AX".into())));
        assert_eq!(kind("https://video.nest.com/clip/f34c9dd237a44eca9a0001af685e3dff"), Some(Kind::Clip("f34c9dd237a44eca9a0001af685e3dff".into())));
        assert_eq!(kind("https://video.nest.com/embedded/clip/34e0432adc3c46a98529443d8ad5aa76"), Some(Kind::Clip("34e0432adc3c46a98529443d8ad5aa76".into())));
        assert!(!matches("https://nest.com/cameras/"));
        let item = serde_json::json!({"uuid": "76ef", "live_stream_host": "stream-us1-alfa.dropcam.com:443", "nexus_api_nest_domain_host": "nexusapi-us1.camera.home.nest.com", "title": "", "name": "Harbor", "description": "<null>"});
        let m = live_media(&item, "4fvYdSo8AX", "u").unwrap();
        assert_eq!(m.title, "Harbor");
        assert_eq!(m.formats[0].url, "https://stream-us1-alfa.dropcam.com:443/nexus_aac/76ef/playlist.m3u8?public=4fvYdSo8AX");
        assert_eq!(m.description, None);
        let c = clip_media(&serde_json::json!({"title": "", "start_time": 1735413474.468, "download_url": "https://clips.dropcam.com/f.mp4"}), "f34c", "u").unwrap();
        assert_eq!(c.title, "NestClip video #f34c");
        assert_eq!(c.upload_date.as_deref(), Some("20241228"));
    }
}
