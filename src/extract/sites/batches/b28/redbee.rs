//! UK Parliament's Parliament Live (`parliamentlive.tv/Event/Index/<uuid>`), on Red Bee Media's exposure API: an
//! anonymous session (`auth/anonymous`, with a made-up device id as the web player sends) is entitled to the event's
//! HLS/DASH streams; DRM-only streams answer DRM_PROTECTED. The site's share API gives the title and start time.

use super::common::{re, set_time};
use crate::extract::util::{jstr, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::{json, Value};
use std::sync::OnceLock;

const API: &str = "https://exposure.api.redbee.live/v2/customer/UKParliament/businessunit/ParliamentLive";

fn event_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"(?i)^https?://(?:www\.)?parliamentlive\.tv/Event/Index/([\da-f]{8}-[\da-f]{4}-[\da-f]{4}-[\da-f]{4}-[\da-f]{12})")
        .captures(url)
        .map(|c| c[1].to_ascii_lowercase())
}

pub fn matches(url: &str) -> bool {
    event_id(url).is_some()
}

/// A UUID-shaped device id, different per run.
fn device_id() -> String {
    let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0) ^ ((std::process::id() as u128) << 64);
    let h = format!("{:032x}", n);
    format!("{}-{}-4{}-8{}-{}", &h[0..8], &h[8..12], &h[13..16], &h[17..20], &h[20..32])
}

/// Formats of an entitlement's `formats` list; whether every one of them is DRM'd.
fn formats(play: &Value) -> (Vec<Format>, bool) {
    let mut out = Vec::new();
    let mut clear = false;
    let mut any = false;
    for f in play["formats"].as_array().into_iter().flatten() {
        let Some(u) = jstr(f, &["mediaLocator"]) else { continue };
        any = true;
        let drm = f["drm"].as_object().is_some_and(|o| !o.is_empty()) || f["drm"].as_bool() == Some(true);
        if drm {
            continue;
        }
        match jstr(f, &["format"]).as_deref() {
            Some("HLS") => out.push(Format::hls("hls", &u)),
            Some("DASH") => out.push(Format::dash("dash", &u)),
            _ => continue,
        }
        clear = true;
    }
    (out, any && !clear)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = event_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let dev = device_id();
    let session = http.post_json(&format!("{API}/auth/anonymous"), &json!({"deviceId": dev, "device": {"deviceId": dev, "name": "Mozilla Firefox 102", "type": "WEB"}}), &[]).await?;
    let token = jstr(&session, &["sessionToken"]).ok_or_else(|| ExtractError::parse("Parliament Live: no session"))?;
    let bearer = format!("Bearer {token}");
    let (status, play) = http.get_json_status(&format!("{API}/entitlement/{id}/play"), &[("Authorization", &bearer), ("Accept", "application/json, text/plain, */*")]).await?;
    if status >= 400 {
        let msg = jstr(&play, &["message"]).unwrap_or_else(|| format!("status {status}"));
        return Err(if msg.contains("GEO") { ExtractError::new("GEO_BLOCKED", format!("Parliament Live: {msg}")) } else { ExtractError::unavailable(format!("Parliament Live: {msg}")) });
    }
    let (formats, drm_only) = formats(&play);
    if drm_only {
        return Err(ExtractError::drm("Parliament Live"));
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Parliament Live: no stream for this event"));
    }
    let info = http.get_json(&format!("https://www.parliamentlive.tv/Event/GetShareVideo/{id}"), &[]).await.unwrap_or(Value::Null);
    let mut m = Media {
        title: jstr(&info, &["event", "title"]).unwrap_or_else(|| id.clone()),
        id,
        extractor: "parliamentlive.tv".into(),
        webpage_url: url.to_string(),
        thumbnail: jstr(&info, &["thumbnailUrl"]),
        formats,
        ..Default::default()
    };
    set_time(&mut m, jstr(&info, &["event", "publishedStartTime"]).and_then(|t| unix_from_iso(&t)));
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_formats() {
        assert_eq!(event_id("http://parliamentlive.tv/Event/Index/c1e9d44d-fd6c-4263-b50f-97ed26cc998b").as_deref(), Some("c1e9d44d-fd6c-4263-b50f-97ed26cc998b"));
        assert!(matches("http://parliamentlive.tv/event/index/3f24936f-130f-40bf-9a5d-b3d6479da6a4"));
        assert!(!matches("https://parliamentlive.tv/Commons"));
        assert_eq!(device_id().len(), 36);
        let (f, drm) = formats(&json!({"formats":[{"format":"HLS","mediaLocator":"https://h/a.m3u8"},{"format":"DASH","mediaLocator":"https://h/a.mpd","drm":{"com.widevine.alpha":{}}}]}));
        assert_eq!((f.len(), drm), (1, false));
        let (f, drm) = formats(&json!({"formats":[{"format":"DASH","mediaLocator":"https://h/a.mpd","drm":{"x":{}}}]}));
        assert_eq!((f.len(), drm), (0, true));
    }
}
