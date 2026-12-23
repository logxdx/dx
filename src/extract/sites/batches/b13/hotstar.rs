//! JioHotstar: titles (`hotstar.com/[in/]movies|sports|clips|shows/.../<slug>/<10-digit id>`) and shows' episode lists
//! (`hotstar.com/[in/]tv|shows/<slug>/<id>`). Playback needs a signed-in session (the `userUP` cookie, from
//! `--cookies`) and an Indian connection; the watch API is signed with the Akamai token the web and app players build
//! in the open (an HMAC-SHA256 over the server time). Most titles are Widevine-encrypted and answer DRM_PROTECTED;
//! only plain HLS/DASH renditions are kept. The v1 metadata API that lists a show's episodes has been switched off
//! (HTTP 410, December 2026), so show pages answer VIDEO_UNAVAILABLE when it refuses.

use super::common::{cookie, hmac_sha256_hex, now_secs, uuid4};
use crate::extract::util::{base64_decode, enc, host, jstr, path_parts, unix_from_iso, url_ext};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::{json, Value};

const BASE: &str = "https://www.hotstar.com";
const API_V1: &str = "https://api.hotstar.com/o/v1";
const API_V2: &str = "https://www.hotstar.com/api/internal/bff/v2";
const AKAMAI_KEY: [u8; 16] = [0x05, 0xfc, 0x1a, 0x01, 0xca, 0xc9, 0x4b, 0xc4, 0x12, 0xfc, 0x53, 0x12, 0x07, 0x75, 0xf9, 0xee];
const TOKEN: &str = "userUP";

/// The app identities the watch API expects (free tier, and the TV app for subscribers), as yt-dlp sends them.
const FREE_HEADERS: [(&str, &str); 3] = [
    ("User-Agent", "Hotstar;in.startv.hotstar/25.06.30.0.11580 (Android/12)"),
    ("x-hs-client", "platform:android;app_id:in.startv.hotstar;app_version:25.06.30.0;os:Android;os_version:12;schema_version:0.0.1523"),
    ("x-hs-platform", "android"),
];
const SUB_HEADERS: [(&str, &str); 3] = [
    ("User-Agent", "Disney+;in.startv.hotstar.dplus.tv/23.08.14.4.2915 (Android/13)"),
    ("x-hs-client", "platform:androidtv;app_id:in.startv.hotstar.dplus.tv;app_version:23.08.14.4;os:Android;os_version:13;schema_version:0.0.970"),
    ("x-hs-platform", "androidtv"),
];

enum Kind {
    /// (yt-dlp's URL type: movies, sports, tv, shows, clips, episode or none; the content id)
    Video(Option<String>, String),
    Series(String, String),
}

fn is_id(s: &str) -> bool {
    s.len() == 10 && s.chars().all(|c| c.is_ascii_digit())
}

fn kind(url: &str) -> Option<Kind> {
    if host(url) != "hotstar.com" {
        return None;
    }
    let mut p = path_parts(url);
    if p.first().map(String::as_str) == Some("in") {
        p.remove(0);
        if p.first().map(String::as_str) == Some("in") {
            return None;
        }
    }
    let first = p.first()?.as_str();
    if matches!(first, "tv" | "shows") && p.len() == 3 && p[2].chars().all(|c| c.is_ascii_digit()) {
        let root = format!("{BASE}/in/{}", p.join("/"));
        return Some(Kind::Series(p[2].clone(), root));
    }
    match first {
        // `tv|shows/<show>/<season>/<slug>/<id>`
        "tv" | "shows" => p.get(4).filter(|id| is_id(id)).map(|id| Kind::Video(Some(first.to_string()), id.clone())),
        // `movies|sports|clips|episode/.../<slug>/<id>`: the last id with a slug before it.
        "movies" | "sports" | "clips" | "episode" => (2..p.len()).rev().find(|&i| is_id(&p[i])).map(|i| Kind::Video(Some(first.to_string()), p[i].clone())),
        _ => p.get(1).filter(|id| is_id(id)).map(|id| Kind::Video(None, id.clone())),
    }
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// The Akamai `hotstarauth` token for server time `st`.
fn akamai_auth(st: i64) -> String {
    let auth = format!("st={st}~exp={}~acl=/*", st + 6000);
    let mac = hmac_sha256_hex(&AKAMAI_KEY, auth.as_bytes());
    format!("{auth}~hmac={mac}")
}

/// Whether the `userUP` token (a JWT) carries an Indian subscription that has not expired at `now`.
fn has_subscription(token: Option<&str>, now: i64) -> bool {
    let Some(payload) = token.and_then(|t| t.split('.').nth(1)).and_then(base64_decode) else { return false };
    let Ok(claims) = serde_json::from_slice::<Value>(&payload) else { return false };
    let sub: Value = match &claims["sub"] {
        Value::String(s) => serde_json::from_str(s).unwrap_or(Value::Null),
        v => v.clone(),
    };
    sub["subscriptions"]["in"].as_array().into_iter().flatten().filter_map(|s| jstr(s, &["expiry"]).and_then(|e| unix_from_iso(&e))).max().unwrap_or(0) > now
}

async fn v1(http: &Http, path: &str) -> Result<Value> {
    http.get_json(&format!("{API_V1}/{path}"), &[("x-country-code", "IN"), ("x-platform-code", "PCTV")]).await
}

/// The server's clock (`x-origin-date` of the home page), which the token must be signed with.
async fn server_time(http: &Http) -> i64 {
    match http.client().get(format!("{BASE}/in")).header("User-Agent", http.user_agent.as_str()).send().await {
        Ok(r) => r.headers().get("x-origin-date").and_then(|v| v.to_str().ok()).and_then(|v| v.trim().parse().ok()).unwrap_or_else(now_secs),
        Err(_) => now_secs(),
    }
}

/// The playback sets of a watch answer's player widget: (content URL, playback tags).
fn playback_sets(watch: &Value) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let wrappers = watch["page"]["spaces"]["player"]["widget_wrappers"].as_array().cloned().unwrap_or_default();
    for w in wrappers.iter().filter(|w| jstr(w, &["template"]).as_deref() == Some("PlayerWidget")) {
        let pc = &w["widget"]["data"]["player_config"];
        for asset in ["media_asset", "media_asset_v2"] {
            for which in ["primary", "fallback"] {
                let set = &pc[asset][which];
                if let Some(u) = jstr(set, &["content_url"]).filter(|u| u.starts_with("http")) {
                    out.push((u, jstr(set, &["playback_tags"]).unwrap_or_default()));
                }
            }
        }
    }
    out
}

/// `key:value;key:value` playback tags.
fn tag(tags: &str, key: &str) -> Option<String> {
    tags.split(';').find_map(|t| t.split_once(':').filter(|(k, _)| *k == key).map(|(_, v)| v.to_string()))
}

async fn video(http: &Http, url: &str, ty: Option<String>, id: &str) -> Result<Extracted> {
    let token = cookie(http, url, TOKEN).or_else(|| cookie(http, "https://www.hotstar.com/", TOKEN));
    if token.is_none() {
        return Err(ExtractError::login("Hotstar: playback needs a signed-in session (pass --cookies with the userUP cookie)"));
    }
    let v1_type = match ty.as_deref() {
        Some("movies") => "movie",
        Some("sports") => "match",
        Some("tv" | "shows") => "episode",
        _ => "content",
    };
    let detail = v1(http, &format!("{v1_type}/detail?tas=5&contentId={id}")).await.ok();
    let item = detail.as_ref().map(|d| d["body"]["results"]["item"].clone()).unwrap_or(Value::Null);
    if item["drmProtected"].as_bool() == Some(true) {
        return Err(ExtractError::drm("Hotstar"));
    }
    let content_type = jstr(&item, &["contentType"]).unwrap_or_else(|| match v1_type {
        "movie" => "MOVIE".into(),
        "match" => "SPORT".into(),
        _ => "CLIPS".into(),
    });
    let st = server_time(http).await;
    let caps = json!({
        "package": ["dash", "hls"], "container": ["fmp4", "fmp4br", "ts"], "ads": ["non_ssai", "ssai"],
        "audio_channel": ["stereo", "dolby51", "atmos"], "encryption": ["plain", "widevine"],
        "video_codec": ["h264", "h265"], "video_codec_non_secure": ["h264", "h265", "vp9"], "ladder": ["phone", "tv", "full"],
        "resolution": ["hd", "4k"], "true_resolution": ["hd", "4k"], "dynamic_range": ["sdr", "hdr"],
    });
    let drm_params = json!({"widevine_security_level": ["SW_SECURE_DECODE", "SW_SECURE_CRYPTO"], "hdcp_version": ["HDCP_V2_2", "HDCP_V2_1", "HDCP_V2", "HDCP_V1"]});
    let q = format!(
        "{API_V2}/pages/watch?content_id={id}&filters={}&client_capabilities={}&drm_parameters={}",
        enc(&format!("content_type={content_type}")),
        enc(&caps.to_string()),
        enc(&drm_params.to_string())
    );
    let subscribed = has_subscription(token.as_deref(), st);
    let auth = akamai_auth(st);
    let device = cookie(http, "https://www.hotstar.com/", "deviceId").unwrap_or_else(uuid4);
    let mut h: Vec<(&str, &str)> = if subscribed { SUB_HEADERS.to_vec() } else { FREE_HEADERS.to_vec() };
    h.extend([("hotstarauth", auth.as_str()), ("x-hs-device-id", device.as_str()), ("content-type", "application/json")]);
    if let Some(t) = token.as_deref() {
        h.push(("x-hs-usertoken", t));
    }
    let (status, watch) = http.get_json_status(&q, &h).await?;
    if status == 403 || status == 474 {
        return Err(ExtractError::new("GEO_BLOCKED", "Hotstar: this title plays only in India"));
    }
    let watch = watch.get("success").filter(|s| s.is_object()).cloned().ok_or_else(|| ExtractError::unavailable(format!("Hotstar: the watch API refused ({status})")))?;
    let referer = format!("{BASE}/in");
    let mut formats = Vec::new();
    let mut drm = false;
    for (n, (u, tags)) in playback_sets(&watch).into_iter().enumerate() {
        if tag(&tags, "encryption").is_some_and(|e| e != "plain") {
            drm = true;
            continue;
        }
        let u = crate::extract::util::regex_cached(r"//staragvod(\d)").unwrap().replace(&u, "//staragvodweb$1").into_owned();
        let ext = url_ext(&u).unwrap_or_default();
        let mut f = if tags.contains("package:hls") || ext == "m3u8" {
            Format::hls(&format!("hls-{n}"), &u)
        } else if tags.contains("package:dash") || ext == "mpd" {
            Format::dash(&format!("dash-{n}"), &u)
        } else if ext == "f4m" {
            continue;
        } else {
            Format::http(&format!("http-{n}"), &u, "mp4")
        };
        f.language = tag(&tags, "language");
        f.dynamic_range = tag(&tags, "dynamic_range");
        f.format_note = [tag(&tags, "ladder"), tag(&tags, "audio_channel")].into_iter().flatten().reduce(|a, b| format!("{a}, {b}"));
        formats.push(f.header("Referer", &referer));
    }
    if formats.is_empty() {
        return Err(if drm {
            ExtractError::drm("Hotstar")
        } else if !subscribed {
            ExtractError::login("Hotstar: your account does not have access to this content")
        } else {
            ExtractError::unavailable("Hotstar gave no stream")
        });
    }
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title: jstr(&item, &["title"]).unwrap_or_else(|| id.to_string()),
        extractor: "hotstar".into(),
        webpage_url: url.to_string(),
        formats,
        ..Default::default()
    }))
}

async fn series(http: &Http, id: &str, root: &str) -> Result<Extracted> {
    let show = v1(http, &format!("show/detail?contentId={id}")).await.map_err(|e| ExtractError::unavailable(format!("Hotstar's show API refused ({})", e.message)))?;
    let eid = match &show["body"]["results"]["item"]["id"] {
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        _ => {
            let msg = jstr(&show, &["body", "message"]).unwrap_or_else(|| "no show id".into());
            return Err(ExtractError::unavailable(format!("Hotstar's show API: {msg}")));
        }
    };
    let mut entries = Vec::new();
    for page in 0..100 {
        let r = v1(http, &format!("tray/g/1/items?etid=0&eid={eid}&tao={}&tas=100", page * 100)).await?;
        let results = &r["body"]["results"];
        let items = results["assets"]["items"].as_array().or_else(|| results["items"].as_array()).cloned().unwrap_or_default();
        if items.is_empty() {
            break;
        }
        for it in &items {
            let cid = match &it["contentId"] {
                Value::Number(n) => n.to_string(),
                Value::String(s) => s.clone(),
                _ => continue,
            };
            entries.push(Entry { url: format!("{root}/ignore_me/{cid}"), id: Some(cid), title: jstr(it, &["title"]), ..Default::default() });
        }
        if items.len() < 100 {
            break;
        }
    }
    Ok(Extracted::Playlist(Playlist {
        id: id.to_string(),
        title: id.to_string(),
        extractor: "hotstar:series".into(),
        webpage_url: root.to_string(),
        uploader: None,
        entries,
    }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Video(ty, id) => video(http, url, ty, &id).await,
        Kind::Series(id, root) => series(http, &id, &root).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn k(url: &str) -> Option<String> {
        kind(url).map(|k| match k {
            Kind::Video(t, i) => format!("video {} {i}", t.unwrap_or_default()),
            Kind::Series(i, _) => format!("series {i}"),
        })
    }

    #[test]
    fn kinds() {
        assert_eq!(k("https://www.hotstar.com/can-you-not-spread-rumours/1000076273").as_deref(), Some("video  1000076273"));
        assert_eq!(k("https://www.hotstar.com/tv/ek-bhram-sarvagun-sampanna/s-2116/janhvi-targets-suman/1000234847").as_deref(), Some("video tv 1000234847"));
        assert_eq!(k("https://www.hotstar.com/in/shows/anupama/1260022017/anupama-anuj-share-a-moment/1000282843").as_deref(), Some("video shows 1000282843"));
        assert_eq!(k("https://www.hotstar.com/in/clips/e3-sairat-kahani-pyaar-ki/1000262286").as_deref(), Some("video clips 1000262286"));
        assert_eq!(k("https://www.hotstar.com/in/movies/premam/1000091195").as_deref(), Some("video movies 1000091195"));
        assert_eq!(k("https://www.hotstar.com/in/sports/cricket/follow-the-blues-2021/recap-eng-fight-back-on-day-2/1260066104").as_deref(), Some("video sports 1260066104"));
        assert_eq!(k("https://www.hotstar.com/in/tv/radhakrishn/1260000646").as_deref(), Some("series 1260000646"));
        assert_eq!(k("https://www.hotstar.com/tv/dancee-/1260050431").as_deref(), Some("series 1260050431"));
        assert_eq!(k("https://www.hotstar.com/in/tv/mahabharat/435/").as_deref(), Some("series 435"));
        assert!(k("https://www.hotstar.com/in").is_none());
        assert!(k("https://www.hotstar.com/in/in/x/1000076273").is_none());
    }

    #[test]
    fn signing_and_tokens() {
        // Same token as yt-dlp's `_call_api_impl` for st=1700000000.
        assert_eq!(
            akamai_auth(1_700_000_000),
            "st=1700000000~exp=1700006000~acl=/*~hmac=e098c13740421c4be86a798652045d64376c4d7185c83830feb3e27d118978fb"
        );
        assert_eq!(tag("encryption:plain;package:hls;ladder:tv", "package").as_deref(), Some("hls"));
        // {"sub":"{\"subscriptions\":{\"in\":[{\"expiry\":\"2030-01-01T00:00:00Z\"}]}}"}
        let payload = super::super::common::base64_encode(br#"{"sub":"{\"subscriptions\":{\"in\":[{\"expiry\":\"2030-01-01T00:00:00Z\"}]}}"}"#, true);
        let jwt = format!("x.{}.y", payload.trim_end_matches('='));
        assert!(has_subscription(Some(&jwt), 1_700_000_000));
        assert!(!has_subscription(Some(&jwt), 1_990_000_000));
        assert!(!has_subscription(None, 0));
    }
}
