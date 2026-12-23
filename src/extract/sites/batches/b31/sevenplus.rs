//! 7plus (`7plus.com.au/<show>?episode-id=<id>`): Seven's video service answers a Brightcove Playback API document
//! for `ref:<episode id>`; the episode panel of the page's component feed gives the title and synopsis. The service
//! only plays in Australia (an error code such as a geo block is passed on), and signed-in episodes use the
//! `glt_<key>` login cookie through Gigya and 7plus's token endpoint, as yt-dlp does.

use super::common::brightcove_playback;
use crate::extract::util::{enc, jstr, query_param};
use crate::extract::{ExtractError, Extracted, Http, Result};
use serde_json::{json, Value};

/// (path with query, episode id).
fn episode(url: &str) -> Option<(String, String)> {
    let u = url::Url::parse(url).ok()?;
    if u.host_str()?.trim_start_matches("www.") != "7plus.com.au" {
        return None;
    }
    let id = query_param(url, "episode-id").filter(|i| !i.is_empty())?;
    let path = format!("{}?{}", u.path().trim_start_matches('/'), u.query().unwrap_or(""));
    Some((path, id))
}

pub fn matches(url: &str) -> bool {
    episode(url).is_some()
}

/// A signed-in viewer's bearer token, from the Gigya login cookie (`glt_<api key>`), or `None`.
async fn token(http: &Http) -> Option<String> {
    let header = http.cookie_header("https://7plus.com.au/")?;
    let (name, login_token) = header.split("; ").filter_map(|p| p.split_once('=')).find(|(k, _)| k.starts_with("glt_"))?;
    let api_key = name.trim_start_matches("glt_");
    let jwt = http
        .get_json(
            &format!(
                "https://login.7plus.com.au/accounts.getJWT?APIKey={}&sdk=js_latest&login_token={}&authMode=cookie&pageURL={}&sdkBuild=12471&format=json",
                enc(api_key),
                enc(login_token),
                enc("https://7plus.com.au/")
            ),
            &[],
        )
        .await
        .ok()?;
    let id_token = jstr(&jwt, &["id_token"])?;
    let t = http.post_json("https://7plus.com.au/auth/token", &json!({"idToken": id_token, "platformId": "web", "regSource": "7plus"}), &[]).await.ok()?;
    jstr(&t, &["token"])
}

fn playback_error(v: &Value) -> ExtractError {
    let code = v[0]["error_code"].as_str().or_else(|| v["error_code"].as_str()).unwrap_or("unknown error").to_string();
    let up = code.to_ascii_uppercase();
    if up.contains("GEO") || up.contains("COUNTRY") || up.contains("REGION") {
        ExtractError::new("GEO_BLOCKED", format!("7plus: {code} (7plus plays only in Australia)"))
    } else if up.contains("NOT_FOUND") {
        ExtractError::unavailable(format!("7plus: {code}"))
    } else if up.contains("AUTH") || up.contains("LOGIN") || up.contains("TOKEN") {
        ExtractError::login(format!("7plus: {code} (use --cookies from a signed-in 7plus session)"))
    } else {
        ExtractError::new("EXTRACTOR_FAILED", format!("7plus: {code}"))
    }
}

/// (title, synopsis, series) from the component feed's `infoPanel`.
fn info_panel(content: &Value) -> Option<(Option<String>, Option<String>, Option<String>)> {
    let item = content["items"].as_array()?.iter().find(|i| i["componentData"]["componentType"].as_str() == Some("infoPanel"))?;
    Some((jstr(item, &["title"]), jstr(item, &["shortSynopsis"]), jstr(item, &["seriesLogo", "name"])))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (path, id) = episode(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let bearer = token(http).await.map(|t| format!("Bearer {t}"));
    let mut headers: Vec<(&str, &str)> = Vec::new();
    if let Some(b) = &bearer {
        headers.push(("Authorization", b));
    }
    let api = format!(
        "https://videoservice.swm.digital/playback?appId=7plus&deviceType=web&platformType=web&accountId=5303576322001&referenceId={}&deliveryId=csai&videoType=vod",
        enc(&format!("ref:{id}"))
    );
    let (status, v) = http.get_json_status(&api, &headers).await?;
    if status >= 400 {
        return Err(playback_error(&v));
    }
    let mut media = v["media"].clone();
    // yt-dlp clears each source's `rule` (the ad-insertion rule) from its link.
    if let Some(sources) = media["sources"].as_array_mut() {
        for s in sources {
            if let Some(src) = s["src"].as_str().and_then(|u| url::Url::parse(u).ok()) {
                let mut u = src.clone();
                let pairs: Vec<(String, String)> = src.query_pairs().filter(|(k, _)| k != "rule").map(|(k, v)| (k.into_owned(), v.into_owned())).collect();
                u.query_pairs_mut().clear().extend_pairs(pairs).append_pair("rule", "");
                s["src"] = Value::String(u.to_string());
            }
        }
    }
    let mut drm = false;
    let mut m = brightcove_playback(&media, &id, &mut drm);
    if m.formats.is_empty() {
        return Err(if drm { ExtractError::drm("7plus") } else { ExtractError::unavailable("7plus: no playable source for this episode") });
    }
    if let Ok(content) = http.get_json(&format!("https://component-cdn.swm.digital/content/{path}"), &[("market-id", "4")]).await {
        if let Some((title, desc, series)) = info_panel(&content) {
            if let Some(t) = title {
                m.title = t;
            }
            if desc.is_some() {
                m.description = desc;
            }
            m.channel = series;
        }
    }
    m.id = id;
    m.extractor = "7plus".into();
    m.webpage_url = url.to_string();
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(episode("https://7plus.com.au/MTYS?episode-id=MTYS7-003"), Some(("MTYS?episode-id=MTYS7-003".into(), "MTYS7-003".into())));
        assert!(!matches("https://7plus.com.au/MTYS"));
    }

    #[test]
    fn errors() {
        let v: Value = serde_json::from_str(r#"[{"error_code":"VIDEO_NOT_FOUND","message":"x"}]"#).unwrap();
        assert_eq!(playback_error(&v).code, "VIDEO_UNAVAILABLE");
        let g: Value = serde_json::from_str(r#"[{"error_code":"CLIENT_GEO"}]"#).unwrap();
        assert_eq!(playback_error(&g).code, "GEO_BLOCKED");
        let c: Value = serde_json::from_str(r#"{"items":[{"componentData":{"componentType":"infoPanel"},"title":"S7 E3 - Wolves","shortSynopsis":"s","seriesLogo":{"name":"Mighty"}}]}"#).unwrap();
        assert_eq!(info_panel(&c).unwrap().0.as_deref(), Some("S7 E3 - Wolves"));
    }
}
