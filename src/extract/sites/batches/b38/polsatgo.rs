//! Polsat Go / Polsat Box Go (yt-dlp's PolsatGo): `polsat[box]go.pl/.../<media id>`. Cyfrowy Polsat's mobile JSON-RPC
//! API (`b2c-mobile.redefine.pl/rpc/...`): `navigation/prePlayData` lists the media sources, and `drm/getPseudoLicense`
//! gives each source's link (asked for as a non-Widevine Android client, as yt-dlp does, so only clear streams come
//! back). The API now answers that Polsat Go has closed; its message is passed on.

use super::common::{post_status, re, uuid4};
use crate::extract::util::jstr;
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::{json, Value};
use std::sync::OnceLock;

const SITE: &str = "Polsat Go";

fn media_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    Some(re(&RE, r"^https?://(?:www\.)?polsat(?:box)?go\.pl/.+/([0-9a-fA-F]+)(?:[/#?]|$)").captures(url)?[1].to_string())
}

pub fn matches(url: &str) -> bool {
    media_id(url).is_some()
}

fn rpc_body(method: &str, params: Value, device: &str) -> String {
    let mut p = params;
    p["userAgentData"] = json!({"deviceType": "mobile", "application": "native", "os": "android", "build": 10003, "widevine": false, "portal": "pg", "player": "cpplayer"});
    p["deviceId"] = json!({"type": "other", "value": device});
    p["clientId"] = json!(device);
    p["cpid"] = json!(1);
    json!({"method": method, "id": "2137", "jsonrpc": "2.0", "params": p}).to_string()
}

/// The `result` of an answer, or the error it carries.
fn result(v: &Value) -> Result<Value> {
    if let Some(r) = v.get("result").filter(|r| !r.is_null() && *r != &Value::Bool(false)) {
        return Ok(r.clone());
    }
    let code = v["error"]["code"].as_i64().unwrap_or(0);
    let user = jstr(v, &["error", "data", "userMessage"]).unwrap_or_default();
    let msg = jstr(v, &["error", "message"]).unwrap_or_else(|| "no result".into());
    Err(match code {
        // The API does not say which of the two it is.
        13404 => ExtractError::unavailable(format!("{SITE}: this video is either unavailable in your region or DRM-protected")),
        13403 => ExtractError::unavailable(format!("{SITE}: {msg} - {user}")),
        _ => ExtractError::new("EXTRACTOR_FAILED", format!("{SITE} said: {msg} - {user}")),
    })
}

async fn call(http: &Http, endpoint: &str, method: &str, params: Value, device: &str) -> Result<Value> {
    let (_, text) = post_status(http, &format!("https://b2c-mobile.redefine.pl/rpc/{endpoint}/"), rpc_body(method, params, device), "application/json", &[]).await?;
    let v: Value = serde_json::from_str(&text).map_err(|_| ExtractError::parse(format!("{SITE}: the API did not answer JSON")))?;
    result(&v)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = media_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let device = uuid4();
    let pre = call(http, "navigation", "prePlayData", json!({"mediaId": id}), &device).await?;
    let media = &pre["mediaItem"];
    let mut formats = Vec::new();
    for src in media["playback"]["mediaSources"].as_array().into_iter().flatten() {
        let Some(sid) = jstr(src, &["id"]) else { continue };
        let Ok(lic) = call(http, "drm", "getPseudoLicense", json!({"mediaId": id, "sourceId": sid}), &device).await else { continue };
        let Some(u) = jstr(&lic, &["url"]).filter(|u| u.starts_with("http")) else { continue };
        let height = jstr(src, &["quality"]).and_then(|q| q.trim_end_matches(|c: char| !c.is_ascii_digit()).parse().ok());
        let mut f = if u.contains(".m3u8") { Format::hls(&format!("hls-{sid}"), &u) } else if u.contains(".mpd") { Format::dash(&format!("dash-{sid}"), &u) } else { Format::http(&sid, &u, "mp4") };
        f.height = height;
        formats.push(f);
    }
    if formats.is_empty() {
        return Err(ExtractError::drm(SITE));
    }
    Ok(Extracted::Video(Media {
        title: jstr(media, &["displayInfo", "title"]).unwrap_or_else(|| id.clone()),
        id,
        extractor: "PolsatGo".into(),
        webpage_url: url.to_string(),
        age_limit: jstr(media, &["displayInfo", "ageGroup"]).and_then(|a| a.parse().ok()),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_rpc() {
        assert_eq!(
            media_id("https://polsatgo.pl/wideo/seriale/swiat-wedlug-kiepskich/5024045/sezon-1/5028300/swiat-wedlug-kiepskich-odcinek-88/4121").as_deref(),
            Some("4121")
        );
        assert_eq!(media_id("https://polsatboxgo.pl/wideo/filmy/x/7f3a9c").as_deref(), Some("7f3a9c"));
        assert!(!matches("https://polsatgo.pl/"));
        let b: Value = serde_json::from_str(&rpc_body("prePlayData", json!({"mediaId": "4121"}), "d")).unwrap();
        assert_eq!((b["method"].as_str(), b["params"]["mediaId"].as_str(), b["params"]["clientId"].as_str()), (Some("prePlayData"), Some("4121"), Some("d")));
        assert_eq!(b["params"]["userAgentData"]["widevine"], false);
        let closed = json!({"error":{"code":13403,"data":{"type":"ForbiddenException","userMessage":"Z uwagi na zamknięcie serwisu Polsat Go usługa została wyłączona."},"message":"Forbidden access"}});
        assert_eq!(result(&closed).unwrap_err().code, "VIDEO_UNAVAILABLE");
        assert!(result(&json!({"error":{"code":13404,"message":"x"}})).unwrap_err().message.contains("region"));
        assert_eq!(result(&json!({"result":{"url":"u"}})).unwrap()["url"], "u");
    }
}
