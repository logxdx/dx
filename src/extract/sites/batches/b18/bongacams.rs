//! BongaCams live rooms (`[xx.]bongacams[N].com|net/<room>`), as yt-dlp's BongaCams extractor: the site's
//! `amf.php` getRoomData call gives the room's video server, whose HLS playlist carries the stream. An offline room
//! answers `NOT_LIVE`; a private or group show is unavailable.

use super::common::{media, rx};
use crate::extract::util::{jstr, ju64};
use crate::extract::{ExtractError, Extracted, Format, Http, Result};
use serde_json::Value;

const RESERVED: &[&str] = &[
    "tools", "members", "profile", "chat", "login", "signup", "join", "female", "male", "couples", "trans", "new-models",
    "tags", "contest", "terms", "privacy", "contact", "dmca", "2257", "affiliates", "help", "faq", "webcam-models",
    "models", "search", "api", "static", "images", "favicon.ico", "robots.txt", "sitemap.xml", "feed", "videos", "photos",
];

fn room(url: &str) -> Option<(String, String)> {
    let c = rx(r"^https?://((?:[^/]+\.)?bongacams\d*\.(?:com|net))/([^/?&#]+)/?(?:[?#]|$)").captures(url)?;
    let id = c[2].to_string();
    if RESERVED.contains(&id.to_ascii_lowercase().as_str()) || id.contains('.') {
        return None;
    }
    Some((c[1].to_ascii_lowercase(), id))
}

pub fn matches(url: &str) -> bool {
    room(url).is_some()
}

fn state(amf: &Value, id: &str) -> Option<ExtractError> {
    let p = &amf["performerData"];
    if p["isOnline"].as_bool() == Some(false) {
        return Some(ExtractError::new("NOT_LIVE", format!("BongaCams: {id} is offline now")));
    }
    if p["isAway"].as_bool() == Some(true) {
        return Some(ExtractError::new("NOT_LIVE", format!("BongaCams: {id} is away")));
    }
    match jstr(p, &["showType"]).as_deref() {
        Some("private" | "group" | "fullprivate") => Some(ExtractError::unavailable(format!("BongaCams: {id} is in a private show"))),
        _ => None,
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (host, id) = room(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let page = format!("https://{host}/{id}");
    let body = http
        .post_form(
            &format!("https://{host}/tools/amf.php"),
            &[("method", "getRoomData"), ("args[]", &id), ("args[]", "false")],
            &[("X-Requested-With", "XMLHttpRequest"), ("Referer", &page)],
        )
        .await?;
    let amf: Value = serde_json::from_str(&body).map_err(|_| ExtractError::parse("BongaCams: room data is not JSON"))?;
    if jstr(&amf, &["status"]).as_deref() == Some("error") || !amf["performerData"].is_object() {
        return Err(ExtractError::unavailable(format!("BongaCams: no room {id}")));
    }
    if let Some(e) = state(&amf, &id) {
        return Err(e);
    }
    let server = jstr(&amf, &["localData", "videoServerUrl"]).ok_or_else(|| ExtractError::new("NOT_LIVE", format!("BongaCams: {id} has no stream now")))?;
    let server = if server.starts_with("//") { format!("https:{server}") } else { server };
    let user = jstr(&amf, &["performerData", "username"]).unwrap_or_else(|| id.clone());
    let display = jstr(&amf, &["performerData", "displayName"]);
    let mut m = media("BongaCams", &id, display.as_deref().unwrap_or(&user), &page);
    m.uploader = display;
    m.uploader_id = Some(user.clone());
    m.like_count = ju64(&amf, &["performerData", "loversCount"]);
    m.is_live = Some(true);
    m.age_limit = Some(18);
    m.formats = vec![Format::hls("hls", &format!("{server}/hls/stream_{user}/playlist.m3u8"))];
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rooms() {
        assert_eq!(room("https://de.bongacams.com/azumi-8"), Some(("de.bongacams.com".into(), "azumi-8".into())));
        assert_eq!(room("https://cn.bongacams.com/azumi-8"), Some(("cn.bongacams.com".into(), "azumi-8".into())));
        assert_eq!(room("https://de.bongacams.net/claireashton"), Some(("de.bongacams.net".into(), "claireashton".into())));
        assert_eq!(room("https://bongacams10.com/x"), Some(("bongacams10.com".into(), "x".into())));
        assert_eq!(room("https://bongacams.com/tools/amf.php"), None);
        assert_eq!(room("https://bongacams.com/female"), None);
        assert_eq!(room("https://bongacams.com/profile/x"), None);
    }

    #[test]
    fn states() {
        let off = serde_json::json!({"performerData": {"isOnline": false}});
        assert_eq!(state(&off, "x").map(|e| e.code), Some("NOT_LIVE"));
        let priv_ = serde_json::json!({"performerData": {"isOnline": true, "showType": "private"}});
        assert_eq!(state(&priv_, "x").map(|e| e.code), Some("VIDEO_UNAVAILABLE"));
        assert!(state(&serde_json::json!({"performerData": {"isOnline": true, "showType": "public"}}), "x").is_none());
    }
}
