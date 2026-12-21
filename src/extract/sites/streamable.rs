//! Streamable (`streamable.com/<id>`, `/e/<id>`, `/o/<id>`, `/s/<id>/...`) through its public videos API.

use crate::extract::util::{abs_url, date_from_unix, host, jnum, jstr, ju64, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn video_id(url: &str) -> Option<String> {
    if host(url) != "streamable.com" {
        return None;
    }
    let parts = path_parts(url);
    let id = match parts.first().map(String::as_str) {
        Some("e" | "o" | "s") => parts.get(1)?,
        Some(_) if parts.len() == 1 => &parts[0],
        _ => return None,
    };
    (id.len() >= 3 && id.chars().all(|c| c.is_ascii_alphanumeric())).then(|| id.clone())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let d: Value = http.get_json(&format!("https://api.streamable.com/videos/{id}"), &[]).await?;
    // status 0/1: uploading or processing; 2: ready; 3: error.
    match d["status"].as_i64() {
        Some(0) | Some(1) => return Err(ExtractError::unavailable("this video is still processing on Streamable")),
        Some(3) => return Err(ExtractError::unavailable("Streamable failed to process this video")),
        _ => {}
    }
    let mut formats = Vec::new();
    let mut duration = None;
    for (key, f) in d["files"].as_object().into_iter().flatten() {
        let Some(u) = jstr(f, &["url"]) else { continue };
        let mut fm = Format::http(key, &abs_url(&u), "mp4");
        fm.width = ju64(f, &["width"]).map(|x| x as u32);
        fm.height = ju64(f, &["height"]).map(|x| x as u32);
        fm.filesize = ju64(f, &["size"]);
        fm.tbr = jnum(f, &["bitrate"]).map(|b| b / 1000.0);
        fm.fps = jnum(f, &["framerate"]);
        fm.preference = Some(if key == "original" { 1 } else if key.contains("mobile") { -1 } else { 0 });
        duration = duration.or(jnum(f, &["duration"]));
        formats.push(fm);
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Streamable has no playable file for this video"));
    }
    let ts = jnum(&d, &["created"]).map(|t| t as i64);
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(&d, &["title"]).unwrap_or_else(|| id.clone()),
        extractor: "streamable".into(),
        webpage_url: format!("https://streamable.com/{id}"),
        uploader: jstr(&d, &["owner", "user_name"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration,
        view_count: ju64(&d, &["plays"]),
        thumbnail: jstr(&d, &["thumbnail_url"]).map(|u| abs_url(&u)),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn ids() {
        assert_eq!(super::video_id("https://streamable.com/dnd1").as_deref(), Some("dnd1"));
        assert_eq!(super::video_id("https://streamable.com/e/dnd1").as_deref(), Some("dnd1"));
        assert_eq!(super::video_id("https://streamable.com/s/okkqk/drxjds").as_deref(), Some("okkqk"));
        assert_eq!(super::video_id("https://streamable.com/login/x"), None);
    }
}
