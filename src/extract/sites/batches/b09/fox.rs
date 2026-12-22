//! FOX (`fox.com/watch/<id>`, FOX Sports replays `foxsports.com/replay/<id>`) through the api3.fox.com API the web
//! player uses: a device token (the player's own one-hour preview pass, or the signed-in `mvpd-auth` cookie from
//! `--cookies`), then `watch` for the stream's release link, which answers the HLS playlist. Full episodes need a TV
//! provider sign-in (LOGIN_REQUIRED) and play only in the US (GEO_BLOCKED). National Geographic TV uses the same API
//! with its own key (see `nationalgeographic.rs`).

use super::common::{post_json_status, random_uuid};
use crate::extract::util::{date_from_unix, host, jnum, jstr, path_parts, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle, Thumbnail};
use serde_json::{json, Value};
use std::collections::BTreeMap;

const API: &str = "https://api3.fox.com/v2.0/";
const FOX_KEY: &str = "6E9S4bmcoNnZwVLOHywOv8PJEdu76cM9";

/// One brand on the FOX API.
pub struct Brand {
    pub name: &'static str,
    pub extractor: &'static str,
    pub home: &'static str,
    pub key: &'static str,
}

const FOX: Brand = Brand { name: "FOX", extractor: "fox", home: "https://www.fox.com/", key: FOX_KEY };

fn is_hex_id(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_hexdigit())
}

fn video_id(url: &str) -> Option<String> {
    if !matches!(host(url).as_str(), "fox.com" | "foxsports.com") {
        return None;
    }
    match path_parts(url).as_slice() {
        [kind, id, ..] if (kind == "watch" || kind == "replay") && is_hex_id(id) => Some(id.clone()),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    extract_brand(http, url, &id, &FOX).await
}

/// The access token of a signed-in session: the `accessToken` of the `mvpd-auth` cookie (URL-encoded JSON).
fn cookie_token(cookie_header: &str) -> Option<String> {
    let raw = cookie_header.split(';').map(str::trim).find_map(|c| c.strip_prefix("mvpd-auth="))?;
    let decoded: String = url::form_urlencoded::parse(format!("v={raw}").as_bytes()).next()?.1.into_owned();
    let v: Value = serde_json::from_str(&decoded).ok()?;
    jstr(&v, &["accessToken"])
}

fn api_error(brand: &Brand, v: &Value, status: u16) -> ExtractError {
    let issues = v["entitlementIssues"].as_array().cloned().unwrap_or_default();
    if issues.iter().any(|e| jnum(e, &["errorCode"]) == Some(1005.0)) {
        return ExtractError::login(format!("{}: this video needs a TV provider sign-in; pass --cookies from a signed-in browser", brand.name));
    }
    let msgs: Vec<String> = issues.iter().filter_map(|e| jstr(e, &["message"])).collect();
    if !msgs.is_empty() {
        return ExtractError::unavailable(format!("{}: {}", brand.name, msgs.join(", ")));
    }
    let msg = jstr(v, &["message"])
        .or_else(|| jstr(v, &["errorMessage"]))
        .or_else(|| jstr(v, &["description"]))
        .unwrap_or_else(|| format!("the API answered {status}"));
    ExtractError::new("EXTRACT_FAILED", format!("{}: {msg}", brand.name))
}

async fn token(http: &Http, brand: &Brand, device: &str) -> Result<String> {
    if let Some(t) = http.cookie_header(brand.home).as_deref().and_then(cookie_token) {
        return Ok(t);
    }
    let key = [("X-Api-Key", brand.key)];
    // The player's free preview pass (the same one fox.com hands an unsigned visitor).
    let pass = format!("{API}previewpassmvpd?device_id={device}&mvpd_id=TempPass_fbcfox_60min");
    if let Ok((200, v)) = http.get_json_status(&pass, &key).await {
        if let Some(t) = jstr(&v, &["accessToken"]) {
            return Ok(t);
        }
    }
    let (status, v) = post_json_status(http, &format!("{API}login"), &json!({ "deviceId": device }), &key).await?;
    jstr(&v, &["accessToken"]).ok_or_else(|| api_error(brand, &v, status))
}

fn watch_body(id: &str, device: &str) -> Value {
    json!({
        "capabilities": ["drm/widevine", "fsdk/yo"],
        "deviceWidth": 1280,
        "deviceHeight": 720,
        "maxRes": "720p",
        "os": "macos",
        "osv": "",
        "provider": {"freewheel": {"did": device}, "vdms": {"rays": ""}, "dmp": {"kuid": "", "seg": ""}},
        "playlist": "",
        "privacy": {"us": "1---"},
        "siteSection": "",
        "streamType": "vod",
        "streamId": id,
    })
}

/// `TV-14` -> 14, `TV-PG` -> 10, ... (yt-dlp's `parse_age_limit`).
fn age_limit(rating: &str) -> Option<u32> {
    let r = rating.trim().to_ascii_uppercase();
    match r.as_str() {
        "TV-Y" | "TV-G" | "G" => Some(0),
        "TV-Y7" => Some(7),
        "TV-PG" | "PG" => Some(10),
        "PG-13" => Some(13),
        "TV-14" => Some(14),
        "R" => Some(16),
        "TV-MA" => Some(17),
        "NC-17" => Some(18),
        _ => r.trim_end_matches('+').parse().ok(),
    }
}

pub async fn extract_brand(http: &Http, url: &str, id: &str, brand: &Brand) -> Result<Extracted> {
    let device = random_uuid();
    let tok = token(http, brand, &device).await?;
    let auth = format!("Bearer {tok}");
    let headers = [("X-Api-Key", brand.key), ("Authorization", auth.as_str())];
    let (status, video) = post_json_status(http, &format!("{API}watch"), &watch_body(id, &device), &headers).await?;
    if status >= 400 {
        return Err(api_error(brand, &video, status));
    }
    let release = jstr(&video, &["url"]).ok_or_else(|| api_error(brand, &video, status))?;
    let (rs, r) = http.get_json_status(&release, &[]).await?;
    if rs >= 400 {
        if jstr(&r, &["exception"]).as_deref() == Some("GeoLocationBlocked") {
            return Err(ExtractError::new("GEO_BLOCKED", format!("{}: this video plays only in the US", brand.name)));
        }
        let msg = jstr(&r, &["description"]).unwrap_or_else(|| format!("the stream link answered {rs}"));
        return Err(ExtractError::unavailable(format!("{}: {msg}", brand.name)));
    }
    let m3u8 = jstr(&r, &["playURL"]).ok_or_else(|| ExtractError::parse(format!("{}: no stream in the answer", brand.name)))?;
    let props = &video["trackingData"]["properties"];
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    if let Some(u) = video["documentReleases"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|d| jstr(d, &["format"]).as_deref() == Some("SCC"))
        .and_then(|d| jstr(d, &["url"]))
    {
        subtitles.insert("en".into(), vec![Subtitle { url: u, ext: "scc".into(), name: None }]);
    }
    let duration = jnum(&video, &["durationInSeconds"]).or_else(|| match &video["duration"] {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => crate::extract::util::parse_duration(s),
        _ => None,
    });
    let ts = jstr(&video, &["datePublished"]).and_then(|d| unix_from_iso(&d));
    let thumb = jstr(&video, &["images", "still", "raw"]);
    let creator = jstr(props, &["brand"]).or_else(|| jstr(props, &["network"])).or_else(|| jstr(&video, &["network"]));
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title: jstr(&video, &["name"]).unwrap_or_else(|| id.to_string()),
        extractor: brand.extractor.into(),
        webpage_url: url.to_string(),
        description: jstr(&video, &["description"]),
        duration,
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        age_limit: jstr(&video, &["contentRating"]).as_deref().and_then(age_limit),
        uploader: creator,
        channel: jstr(&video, &["seriesName"]).or_else(|| jstr(props, &["seriesName"])).or_else(|| jstr(props, &["show"])),
        thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), width: None, height: None }).collect(),
        thumbnail: thumb,
        formats: vec![Format::hls("hls", &m3u8)],
        subtitles,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_parsing() {
        assert_eq!(video_id("https://www.fox.com/watch/4b765a60490325103ea69888fb2bd4e8/").as_deref(), Some("4b765a60490325103ea69888fb2bd4e8"));
        assert!(matches("https://www.foxsports.com/replay/561f3e071347a24e5e877abc56b22e89"));
        assert!(!matches("https://www.fox.com/watch/"));
        assert!(!matches("https://www.fox.com/shows/gotham/"));
        assert!(!matches("https://www.foxnews.com/watch/4b765a60"));
        let c = "a=b; mvpd-auth=%7B%22accessToken%22%3A%22tok123%22%7D; c=d";
        assert_eq!(cookie_token(c).as_deref(), Some("tok123"));
        assert_eq!(cookie_token("a=b"), None);
        assert_eq!(age_limit("TV-14"), Some(14));
        assert_eq!(age_limit("TV-PG"), Some(10));
        let e = api_error(&FOX, &json!({"entitlementIssues": [{"errorCode": 1005, "message": "x"}]}), 403);
        assert_eq!(e.code, "LOGIN_REQUIRED");
        assert_eq!(watch_body("abc", "dev")["streamId"], "abc");
    }
}
