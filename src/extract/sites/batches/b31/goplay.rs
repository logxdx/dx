//! PLAY (formerly GoPlay, `play.tv/video/<program>/<season>/<episode>` or `play.tv/video/<movie>`): the page's
//! Next.js flight data names the video's uuid; the long-form API gives its HLS manifest, or a Google DAI stream whose
//! DASH manifest is used. The API wants the viewer's Cognito id token: dx reads it from the signed-in browser session's
//! `CognitoIdentityServiceProvider.<client>.<user>.idToken` cookie (`--cookies`); without it, LOGIN_REQUIRED. dx does
//! not do yt-dlp's username/password SRP login. Belgian broadcasts may also be geo-limited.

use super::common::{cookie_like, next_flight};
use crate::extract::util::{jstr, json_at};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::{json, Value};

const CLIENT_ID: &str = "6s1h851s8uplco5h6mqh1jac8m";

fn path(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    let h = u.host_str()?.trim_start_matches("www.");
    if h != "play.tv" {
        return None;
    }
    let segs: Vec<&str> = u.path().split('/').filter(|s| !s.is_empty()).collect();
    match segs.as_slice() {
        ["video", _] | ["video", _, _, _] => Some(u.path().trim_end_matches('/').to_string()),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    path(url).is_some()
}

/// The `video` or `meta` object of the flight data whose `path` is `path`.
fn page_meta(flight: &str, path: &str) -> Option<Value> {
    for key in ["\"video\":{", "\"meta\":{"] {
        let mut from = 0;
        while let Some(i) = flight[from..].find(key) {
            let at = from + i + key.len() - 1;
            if let Some(v) = json_at(flight, at) {
                if v["path"].as_str() == Some(path) && v["uuid"].is_string() {
                    return Some(v);
                }
            }
            from = at + 1;
        }
    }
    None
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let p = path(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page_url, html) = http.get_text(url, &[]).await?;
    let flight = next_flight(&html);
    let meta = page_meta(&flight, &p).ok_or_else(|| ExtractError::unavailable("PLAY: no video on this page"))?;
    let video_id = jstr(&meta, &["uuid"]).unwrap_or_default();
    let title = jstr(&meta, &["title"]).unwrap_or_else(|| video_id.clone());
    let token = cookie_like(http, "https://www.play.tv/", &format!("CognitoIdentityServiceProvider.{CLIENT_ID}."), ".idToken")
        .ok_or_else(|| ExtractError::login("PLAY: this video is only available for registered users (use --cookies from a signed-in play.tv session)"))?;
    let auth = format!("Bearer {token}");
    let (status, api) = http.get_json_status(&format!("https://api.play.tv/web/v1/videos/long-form/{video_id}"), &[("Authorization", &auth)]).await?;
    if status == 401 || status == 403 {
        let msg = jstr(&api, &["message"]).unwrap_or_default();
        if msg.to_ascii_lowercase().contains("geo") || msg.to_ascii_lowercase().contains("country") {
            return Err(ExtractError::new("GEO_BLOCKED", format!("PLAY: {msg}")));
        }
        return Err(ExtractError::login(format!("PLAY: {} (refresh the --cookies of your play.tv session)", if msg.is_empty() { "not signed in" } else { &msg })));
    }
    if status >= 400 {
        return Err(ExtractError::unavailable(format!("PLAY: {}", jstr(&api, &["message"]).unwrap_or_else(|| format!("answered {status}")))));
    }
    let formats = if let Some(hls) = jstr(&api, &["manifestUrls", "hls"]) {
        vec![Format::hls("HLS", &hls)]
    } else if let (Some(src), Some(vid)) = (jstr(&api, &["ssai", "contentSourceID"]), jstr(&api, &["ssai", "videoID"])) {
        let dai = http
            .post_json(&format!("https://dai.google.com/ondemand/dash/content/{src}/vid/{vid}/streams"), &json!({"api-key": "null"}), &[])
            .await?;
        let mpd = jstr(&dai, &["stream_manifest"]).ok_or_else(|| ExtractError::parse("PLAY: no DASH manifest from Google DAI"))?;
        vec![Format::dash("dash", &mpd)]
    } else {
        return Err(ExtractError::parse("PLAY: expecting an HLS manifest or a Google SSAI stream"));
    };
    Ok(Extracted::Video(Media {
        id: video_id,
        title,
        extractor: "play.tv".into(),
        webpage_url: page_url,
        description: jstr(&meta, &["description"]).map(|d| d.trim().to_string()),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(
            path("https://www.play.tv/video/de-slimste-mens-ter-wereld/de-slimste-mens-ter-wereld-s22/de-slimste-mens-ter-wereld-s22-aflevering-1").as_deref(),
            Some("/video/de-slimste-mens-ter-wereld/de-slimste-mens-ter-wereld-s22/de-slimste-mens-ter-wereld-s22-aflevering-1")
        );
        assert_eq!(path("https://www.play.tv/video/1917").as_deref(), Some("/video/1917"));
        assert!(!matches("https://www.play.tv/video/a/b"));
        assert!(!matches("https://www.play.tv/programmas/de-mol"));
    }

    #[test]
    fn flight() {
        let f = r#"5:["$","x",null,{"meta":{"brand":{"uuid":"b"},"path":"/video/1917","uuid":"40cac41d","title":"1917","description":" Op ","program":{"subtype":"movie"}}}]"#;
        let m = page_meta(f, "/video/1917").unwrap();
        assert_eq!(m["uuid"], "40cac41d");
        assert!(page_meta(f, "/video/x").is_none());
    }
}
