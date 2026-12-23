//! CamModels live shows (`cammodels.com/cam/<user>`): the performer's stream manifest on Naiad Systems' manifest
//! server lists HLS encodings (and RTMP ones, which dx doesn't play, and JPEG snapshots used as thumbnails). A
//! performer who is offline has no manifest: NOT_LIVE.

use super::common::{media, search};
use crate::extract::util::{jstr, ju64};
use crate::extract::{ExtractError, Extracted, Format, Http, Result, Thumbnail};
use serde_json::Value;

fn user(url: &str) -> Option<String> {
    search(url, &[r"^https?://(?:www\.)?cammodels\.com/cam/([^/?#&]+)"])
}

pub fn matches(url: &str) -> bool {
    user(url).is_some()
}

/// The manifest's HLS formats and JPEG thumbnails.
fn parse_manifest(manifest: &Value) -> (Vec<Format>, Vec<Thumbnail>) {
    let (mut formats, mut thumbs) = (Vec::new(), Vec::new());
    for (fid, fd) in manifest["formats"].as_object().into_iter().flatten() {
        let Some(encodings) = fd["encodings"].as_array() else { continue };
        let vcodec = jstr(fd, &["videoCodec"]);
        let acodec = jstr(fd, &["audioCodec"]);
        for e in encodings {
            let Some(loc) = jstr(e, &["location"]).filter(|u| u.contains("://")) else { continue };
            let height = ju64(e, &["videoHeight"]).map(|h| h as u32);
            let width = ju64(e, &["videoWidth"]).map(|w| w as u32);
            let id = match height {
                Some(h) => format!("{fid}-{h}p"),
                None => fid.clone(),
            };
            if fid.contains("hls") {
                let mut f = Format::http(&id, &loc, "mp4");
                f.protocol = crate::extract::Protocol::M3u8;
                f.width = width;
                f.height = height;
                f.fps = ju64(e, &["fps"]).map(|x| x as f64);
                let (vb, ab) = (ju64(e, &["videoKbps"]), ju64(e, &["audioKbps"]));
                f.abr = ab.map(|x| x as f64);
                f.tbr = match (vb, ab) {
                    (Some(v), Some(a)) => Some((v + a) as f64),
                    (Some(v), None) => Some(v as f64),
                    _ => None,
                };
                f.vcodec = vcodec.clone();
                f.acodec = acodec.clone();
                formats.push(f);
            } else if fid == "jpeg" {
                thumbs.push(Thumbnail { url: loc, width, height });
            }
        }
    }
    (formats, thumbs)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = user(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let manifest = http
        .get_json(&format!("https://manifest-server.naiadsystems.com/live/s:{id}.json"), &[])
        .await
        .map_err(|e| match e.code {
            "NOT_FOUND" => ExtractError::new("NOT_LIVE", format!("CamModels: {id} is not live now")),
            _ => e,
        })?;
    let (formats, thumbnails) = parse_manifest(&manifest);
    if formats.is_empty() {
        return Err(ExtractError::new("NOT_LIVE", format!("CamModels: {id} has no HLS stream now")));
    }
    let mut m = media("CamModels", &id, &id, url);
    m.formats = formats;
    m.thumbnail = thumbnails.last().map(|t| t.url.clone());
    m.thumbnails = thumbnails;
    m.is_live = Some(true);
    m.age_limit = Some(18);
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls_and_manifest() {
        assert_eq!(user("https://www.cammodels.com/cam/AutumnKnight/").as_deref(), Some("AutumnKnight"));
        assert!(user("https://www.cammodels.com/").is_none());
        let m = json!({"formats": {
            "mp4-hls": {"videoCodec": "h264", "audioCodec": "aac", "encodings": [
                {"location": "https://e/a.m3u8", "videoHeight": 720, "videoWidth": 1280, "videoKbps": 2000, "audioKbps": 128}]},
            "mp4-rtmp": {"encodings": [{"location": "rtmp://e/live", "videoHeight": 720}]},
            "jpeg": {"encodings": [{"location": "https://e/s.jpg", "videoHeight": 240, "videoWidth": 320}]},
            "x": "skip"}});
        let (f, t) = parse_manifest(&m);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].format_id, "mp4-hls-720p");
        assert_eq!(f[0].tbr, Some(2128.0));
        assert_eq!(t.len(), 1);
    }
}
