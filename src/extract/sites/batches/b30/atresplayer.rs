//! Atresplayer (`atresplayer.com/<channel>/<section>/<show>/<season or kind>/<slug>_<24-hex id>/`): the API maps
//! the page path to its record (`client/v1/url`), whose `urlVideo` gives the player's sources (HLS, DASH). Most
//! episodes need an Atresplayer account (`--cookies`: LOGIN_REQUIRED otherwise) and many are DRM-protected
//! (DRM_PROTECTED); clips usually play freely.

use crate::extract::util::{date_from_unix, jstr};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

const API: &str = "https://api.atresplayer.com/";

/// (display id, video id, URL path).
fn parse(url: &str) -> Option<(String, String, String)> {
    let u = url::Url::parse(url).ok()?;
    if !matches!(u.host_str()?, "atresplayer.com" | "www.atresplayer.com") {
        return None;
    }
    let path = u.path().to_string();
    let segs: Vec<&str> = path.trim_matches('/').split('/').collect();
    if segs.len() < 5 || segs[..4].iter().any(|s| s.is_empty()) {
        return None;
    }
    let last = segs[4..].join("/");
    let (display, id) = last.rsplit_once('_')?;
    let id: String = id.chars().take(24).collect();
    let ok = id.len() == 24 && id.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase());
    (ok && !display.is_empty()).then(|| (display.to_string(), id, path))
}

pub fn matches(url: &str) -> bool {
    parse(url).is_some()
}

/// Formats of the player's `sources`, and whether a protected source was skipped.
fn formats(video: &Value) -> (Vec<Format>, bool) {
    let mut out = Vec::new();
    let mut drm = false;
    for (i, s) in video["sources"].as_array().into_iter().flatten().enumerate() {
        let Some(src) = s["src"].as_str().filter(|u| u.starts_with("http")) else { continue };
        if s.get("drm").is_some_and(|d| !d.is_null() && d != &Value::Bool(false)) || s.get("keySystems").is_some() {
            drm = true;
            continue;
        }
        match s["type"].as_str().unwrap_or_default() {
            "application/vnd.apple.mpegurl" | "application/hls+legacy" | "application/hls+hevc" => out.push(Format::hls(&format!("hls-{i}"), src)),
            "application/dash+xml" | "application/dash+hevc" => out.push(Format::dash(&format!("dash-{i}"), src)),
            _ => {}
        }
    }
    (out, drm)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (_display, id, path) = parse(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let page = http.get_json(&format!("{API}client/v1/url?href={}", crate::extract::util::enc(&path)), &[]).await?;
    let meta_url = jstr(&page, &["href"]).ok_or_else(|| ExtractError::unavailable("Atresplayer: page not found"))?;
    let meta = http.get_json(&meta_url, &[]).await?;
    let video_url = jstr(&meta, &["urlVideo"]).ok_or_else(|| ExtractError::unavailable("Atresplayer: this page has no video"))?;
    let (status, video) = http.get_json_status(&video_url, &[]).await?;
    if status == 403 || video.get("error").is_some() {
        let err = jstr(&video, &["error"]).unwrap_or_default();
        let desc = jstr(&video, &["error_description"]).unwrap_or_else(|| format!("the player answered {status}"));
        return Err(if err == "required_registered" || err.contains("login") || err.contains("subscription") || err.contains("premium") {
            ExtractError::login(format!("Atresplayer: {desc} (pass --cookies from a signed-in browser)"))
        } else if err.contains("geo") || desc.to_ascii_lowercase().contains("country") || desc.to_ascii_lowercase().contains("país") {
            ExtractError::new("GEO_BLOCKED", format!("Atresplayer: {desc}"))
        } else {
            ExtractError::unavailable(format!("Atresplayer: {desc}"))
        });
    }
    if status >= 400 {
        return Err(ExtractError::new("HTTP_STATUS", format!("Atresplayer: the player answered {status}")));
    }
    let (formats, drm) = formats(&video);
    if formats.is_empty() {
        return Err(if drm { ExtractError::drm("Atresplayer") } else { ExtractError::unavailable("Atresplayer: no stream for this video") });
    }
    let ts = meta["publicationDate"].as_i64().map(|ms| ms / 1000);
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(&meta, &["title"]).or_else(|| jstr(&video, &["titulo"])).unwrap_or(id),
        extractor: "AtresPlayer".into(),
        webpage_url: url.to_string(),
        description: jstr(&meta, &["description"]).or_else(|| jstr(&video, &["descripcion"])),
        duration: meta["duration"].as_f64().or_else(|| video["duration"].as_f64()),
        thumbnail: jstr(&video, &["imgPoster"]).map(|p| format!("{p}1920x1080.jpg")),
        tags: meta["tags"].as_array().into_iter().flatten().filter_map(|t| jstr(t, &["title"])).collect(),
        channel: jstr(&meta, &["channel", "title"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links_and_sources() {
        let (d, id, _) = parse("https://www.atresplayer.com/lasexta/programas/el-objetivo/clips/mbappe-describe-como-entrenador-a-carlo-ancelotti-sabe-cuando-tiene-que-ser-padre-jefe-amigo-entrenador_67f2dfb2fb6ab0e4c7203849/").unwrap();
        assert_eq!(id, "67f2dfb2fb6ab0e4c7203849");
        assert!(d.starts_with("mbappe-describe"));
        assert!(matches("https://www.atresplayer.com/antena3/series/el-secreto-de-puente-viejo/el-chico-de-los-tres-lunares/capitulo-977-29-12-14_5ad51046986b2886722ccdea/"));
        assert!(!matches("https://www.atresplayer.com/lasexta/programas/el-objetivo/"));
        assert!(!matches("https://www.atresplayer.com/a/b/c/d/no-id_123/"));
        let v = json!({"sources": [
            {"src": "https://a/playlist.m3u8", "type": "application/vnd.apple.mpegurl"},
            {"src": "https://a/manifest.mpd", "type": "application/dash+xml"},
            {"src": "https://a/vo.mpd", "type": "application/dashvo+xml"},
            {"src": "https://a/drm.mpd", "type": "application/dash+xml", "drm": {"widevine": {}}}
        ]});
        let (f, drm) = formats(&v);
        assert_eq!(f.len(), 2);
        assert!(drm);
    }
}
