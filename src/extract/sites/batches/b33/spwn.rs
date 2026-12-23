//! SPWN, the Japanese virtual-live platform: an event's streams (`spwn.jp/events/<event>`, a playlist of its videos,
//! or one with `?vid=<video>`) and a fan-club ("crew") content item (`crew.spwn.jp/<brand>/contents/<id>`,
//! `spwn.jp/streams/<id>?planContentId=..&crewBrandSlug=<brand>`). Everything playable needs a signed-in account:
//! SPWN signs in with Firebase, whose refresh token dx takes from a `refreshToken` cookie for spwn.jp in the
//! `--cookies` file (yt-dlp takes the same token as `--password` with `--username refresh`). The HLS segments are
//! CloudFront-signed with the cookies the stream key answer carries, sent with every request.

use super::common::{cap, cookie, next_data};
use crate::extract::util::{date_from_unix, jstr, query_param, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::{json, Value};

/// SPWN's Firebase web API key (the one its web app ships to every browser).
const FIREBASE_KEY: &str = "AIzaSyC-RDWv-QnYNWsJ6geLPpFYArlo2uPWCpA";
const CF_COOKIES: [&str; 3] = ["CloudFront-Key-Pair-Id", "CloudFront-Policy", "CloudFront-Signature"];

#[derive(Debug, PartialEq)]
enum Kind {
    /// (event id, video id).
    Event(String, Option<String>),
    /// (display id, brand slug, plan content id).
    Crew(String, String, String),
}

fn kind(url: &str) -> Option<Kind> {
    if let Some(ev) = cap(r"^https?://spwn\.jp/events/([^/?#]+)", url, "") {
        return Some(Kind::Event(ev, query_param(url, "vid").filter(|v| !v.is_empty())));
    }
    if let Some(c) = crate::extract::util::regex_cached(r"^https?://spwn\.jp/streams/(\w+)\?(?:[^#]+&)?crewBrandSlug=(\w+)").ok()?.captures(url) {
        let plan = query_param(url, "planContentId")?;
        return Some(Kind::Crew(c[1].to_string(), c[2].to_string(), plan));
    }
    let c = crate::extract::util::regex_cached(r"^https?://crew\.spwn\.jp/(\w+)/contents/(\w+)").ok()?.captures(url)?;
    Some(Kind::Crew(c[2].to_string(), c[1].to_string(), c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// A Firebase ID token from the `refreshToken` cookie.
async fn id_token(http: &Http) -> Result<String> {
    let Some(refresh) = cookie(http, "https://spwn.jp/", "refreshToken") else {
        return Err(ExtractError::login(
            "SPWN needs a signed-in account: add your SPWN Firebase refresh token to the --cookies file as a cookie named refreshToken for spwn.jp",
        ));
    };
    let body = http
        .post_form(&format!("https://securetoken.googleapis.com/v1/token?key={FIREBASE_KEY}"), &[("grant_type", "refresh_token"), ("refresh_token", &refresh)], &[])
        .await
        .map_err(|e| if e.code == "HTTP_STATUS" || e.code == "HTTP_FORBIDDEN" { ExtractError::login("SPWN: the refresh token was refused (sign in again)") } else { e })?;
    let v: Value = serde_json::from_str(&body).map_err(|_| ExtractError::parse("SPWN: unreadable token answer"))?;
    jstr(&v, &["id_token"]).ok_or_else(|| ExtractError::login("SPWN: the refresh token was refused (sign in again)"))
}

/// A Firestore document's `fields`.
async fn firestore(http: &Http, path: &str) -> Value {
    let u = format!("https://firestore.googleapis.com/v1/projects/spwn-balus/databases/(default)/documents/{path}");
    http.get_json(&u, &[]).await.map(|v| v["fields"].clone()).unwrap_or(Value::Null)
}

fn sv(fields: &Value, key: &str) -> Option<String> {
    jstr(fields, &[key, "stringValue"]).map(|s| clean(&s)).filter(|s| !s.is_empty())
}

fn clean(s: &str) -> String {
    let t = crate::extract::util::regex_cached(r"(?i)<br\s*/?>").map(|r| r.replace_all(s, "\n").into_owned()).unwrap_or_default();
    let t = crate::extract::util::regex_cached(r"<[^>]+>").map(|r| r.replace_all(&t, "").into_owned()).unwrap_or_default();
    crate::extract::util::html_unescape(t.trim())
}

/// Title, description, thumbnail, start time of an event document.
fn event_meta(ev: &Value, m: &mut Media) {
    if m.title.is_empty() {
        m.title = sv(ev, "title").unwrap_or_default();
    }
    m.description = m.description.take().or_else(|| sv(ev, "description"));
    m.thumbnail = m.thumbnail.take().or_else(|| sv(ev, "defaultImg"));
    let part = &ev["parts"]["arrayValue"]["values"][0]["mapValue"]["fields"];
    m.timestamp = jstr(part, &["startTime", "timestampValue"]).and_then(|t| unix_from_iso(&t));
    m.upload_date = m.timestamp.map(date_from_unix);
    m.tags = ev["twitterHashTag"]["arrayValue"]["values"].as_array().map(|a| a.iter().filter_map(|t| jstr(t, &["stringValue"])).collect()).unwrap_or_default();
}

/// The HLS format, with the CloudFront cookies every request must carry.
fn signed_hls(m3u8: &str, cookies: &[(String, String)]) -> Result<Format> {
    let mut parts = Vec::new();
    for name in CF_COOKIES {
        let v = cookies.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone()).ok_or_else(|| ExtractError::parse(format!("SPWN: no {name} cookie")))?;
        parts.push(format!("{name}={v}"));
    }
    Ok(Format::hls("hls", m3u8).header("Cookie", &parts.join("; ")).header("Origin", "https://spwn.jp").header("Referer", "https://spwn.jp/"))
}

/// `name=value; Path=...` strings (a `signedCookies` list) as name/value pairs.
fn parse_set_cookies(list: &Value) -> Vec<(String, String)> {
    list.as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s.as_str())
        .flat_map(|s| s.split(';').next().and_then(|kv| kv.trim().split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())))
        .collect()
}

/// A `{"Name": {"value": ...}}` or `{"Name": "..."}` cookie map as name/value pairs.
fn cookie_map(v: &Value) -> Vec<(String, String)> {
    v.as_object()
        .into_iter()
        .flatten()
        .filter_map(|(k, x)| Some((k.clone(), x.as_str().map(str::to_string).or_else(|| jstr(x, &["value"]))?)))
        .collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let k = kind(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let token = id_token(http).await?;
    let bearer = format!("Bearer {token}");
    let headers = [("Authorization", bearer.as_str()), ("Origin", "https://spwn.jp")];
    match k {
        Kind::Event(event, vid) => {
            let content = http.post_json("https://us-central1-spwn-balus.cloudfunctions.net/getStreamingKeyV2/", &json!({"eid": event}), &headers).await?;
            if content["isError"].as_bool() == Some(true) {
                let msg = jstr(&content, &["msg"]).map(|m| clean(&m)).unwrap_or_else(|| "the API answered an error".into());
                return Err(ExtractError::unavailable(format!("SPWN: {msg}")));
            }
            let ev = firestore(http, &format!("events/{event}")).await;
            let event_title = sv(&ev, "title");
            let Some(vid) = vid else {
                let entries = content["videoIds"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v.as_str().map(str::to_string).or_else(|| v.as_i64().map(|n| n.to_string())))
                    .map(|v| Entry { url: format!("https://spwn.jp/events/{event}/streaming?vid={v}"), id: Some(v), ..Default::default() })
                    .collect();
                return Ok(Extracted::Playlist(Playlist {
                    id: event.clone(),
                    title: event_title.unwrap_or(event.clone()),
                    extractor: "SPWN".into(),
                    webpage_url: format!("https://spwn.jp/events/{event}"),
                    uploader: None,
                    entries,
                }));
            };
            let video = firestore(http, &format!("streaming/{event}/videos/{vid}")).await;
            let default = &content["cookies"][vid.as_str()]["default"];
            let m3u8 = jstr(default, &["url"]).filter(|u| u.starts_with("http")).ok_or_else(|| ExtractError::unavailable("SPWN: no stream for this video (is it in your tickets?)"))?;
            let mut m = Media {
                id: vid.clone(),
                title: sv(&video, "name").or(event_title).unwrap_or_default(),
                extractor: "SPWN".into(),
                webpage_url: url.to_string(),
                formats: vec![signed_hls(&m3u8, &cookie_map(&default["cookie"]))?],
                ..Default::default()
            };
            event_meta(&ev, &mut m);
            Ok(Extracted::Video(m))
        }
        Kind::Crew(display, brand, plan) => {
            let (_, page) = http.get_text(&format!("https://crew.spwn.jp/{brand}"), &[]).await?;
            let tenant = next_data(&page)
                .and_then(|d| jstr(&d, &["props", "pageProps", "brandMetadata", "tenantId"]))
                .ok_or_else(|| ExtractError::parse("SPWN: no tenant id on the crew page"))?;
            let content = http
                .post_json("https://prod-crew-api-vllpz7fe5q-an.a.run.app/public/fanclub/getPublicPlanContent", &json!({"planContentId": plan, "tenantId": tenant}), &headers)
                .await?;
            if content["ok"].as_bool() != Some(true) {
                return Err(ExtractError::unavailable(format!("SPWN: {}", jstr(&content, &["status"]).unwrap_or_else(|| "the API answered an error".into()))));
            }
            let c = &content["planContent"];
            let details = &c["details"];
            let mut m = Media {
                id: plan.clone(),
                title: jstr(c, &["planContentName"]).map(|t| clean(&t)).unwrap_or_default(),
                extractor: "SPWNCrew".into(),
                webpage_url: url.to_string(),
                channel: jstr(c, &["brand", "name"]),
                channel_id: Some(brand.clone()),
                thumbnail: jstr(details, &["videoThumbnail"]),
                timestamp: c["publishedAt"].as_i64().map(|ms| ms / 1000),
                ..Default::default()
            };
            m.upload_date = m.timestamp.map(date_from_unix);
            if let Some(event_id) = jstr(details, &["eventId"]) {
                let ev = firestore(http, &format!("events/{event_id}")).await;
                event_meta(&ev, &mut m);
                if details["streamingStatus"] == "beforeLive" {
                    return Err(ExtractError::unavailable("SPWN: this live stream has not started yet"));
                }
            }
            let f = match c["type"].as_str() {
                Some("streaming") => {
                    let d = &details["streamingSource"]["default"];
                    let u = jstr(d, &["url"]).ok_or_else(|| ExtractError::unavailable("SPWN: no stream for this content"))?;
                    signed_hls(&u, &cookie_map(&d["cookie"]))?
                }
                Some("video") => {
                    let u = jstr(details, &["videoURL"]).ok_or_else(|| ExtractError::unavailable("SPWN: no video for this content"))?;
                    signed_hls(&u, &parse_set_cookies(&details["signedCookies"]))?
                }
                t => return Err(ExtractError::parse(format!("SPWN: unsupported content type {t:?}"))),
            };
            m.formats.push(f);
            if m.title.is_empty() {
                m.title = display;
            }
            Ok(Extracted::Video(m))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(kind("https://spwn.jp/events/181217-tubeout-vol1/streaming?vid=Vi181217-tubeout-vol1C1v1"), Some(Kind::Event("181217-tubeout-vol1".into(), Some("Vi181217-tubeout-vol1C1v1".into()))));
        assert_eq!(kind("https://spwn.jp/events/181217-tubeout-vol1"), Some(Kind::Event("181217-tubeout-vol1".into(), None)));
        assert_eq!(
            kind("https://spwn.jp/streams/4is8dCxPgTAdsoZkeHnd?planContentId=pcon_5WCeTfNqMcSyGOQsRSAc&crewBrandSlug=azupri"),
            Some(Kind::Crew("4is8dCxPgTAdsoZkeHnd".into(), "azupri".into(), "pcon_5WCeTfNqMcSyGOQsRSAc".into()))
        );
        assert_eq!(kind("https://crew.spwn.jp/azupri/contents/pcon_x1"), Some(Kind::Crew("pcon_x1".into(), "azupri".into(), "pcon_x1".into())));
        assert!(!matches("https://spwn.jp/"));
    }

    #[test]
    fn cookies() {
        let v = serde_json::json!(["CloudFront-Policy=p; Path=/; Secure", "CloudFront-Signature=s; Path=/", "CloudFront-Key-Pair-Id=k"]);
        let c = parse_set_cookies(&v);
        let f = signed_hls("https://x/a.m3u8", &c).unwrap();
        assert_eq!(f.http_headers.get("Cookie").map(String::as_str), Some("CloudFront-Key-Pair-Id=k; CloudFront-Policy=p; CloudFront-Signature=s"));
        let m = cookie_map(&serde_json::json!({"CloudFront-Policy": {"value": "p"}, "CloudFront-Signature": "s"}));
        assert_eq!(m.len(), 2);
        assert!(signed_hls("https://x/a.m3u8", &m).is_err());
    }
}
