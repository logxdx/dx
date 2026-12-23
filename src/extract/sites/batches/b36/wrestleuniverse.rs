//! WRESTLE UNIVERSE (yt-dlp's WrestleUniverseVOD, WrestleUniversePPV): `wrestle-universe.com/[<lang>/]videos/<id>`
//! and `.../lives/<id>`. Metadata comes from the public API; the stream needs a subscriber's session: the site's
//! `token` cookie (a Firebase ID token, passed with `--cookies`) becomes the watch API's Bearer token. Without it, or
//! once it has expired, LOGIN_REQUIRED. Archives the API only hands out through its RSA-encrypted variant (PPV
//! events, and VODs that answer 400 to the plain call) need an RSA key pair dx has no crate for: EXTRACT_FAILED.

use super::common::re;
use crate::extract::util::{base64_decode, date_from_unix, jnum, jstr};
use crate::extract::{Chapter, ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::{json, Value};
use std::sync::OnceLock;

const API: &str = "https://api.wrestle-universe.com/v1";

fn parse_url(url: &str) -> Option<(bool, Option<String>, String)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"^https?://(?:www\.)?wrestle-universe\.com/(?:(\w{2})/)?(videos|lives)/(\w+)").captures(url)?;
    Some((&c[2] == "lives", c.get(1).map(|m| m.as_str().to_string()), c[3].to_string()))
}

pub fn matches(url: &str) -> bool {
    parse_url(url).is_some()
}

/// The `exp` of a JWT, unverified.
fn jwt_exp(token: &str) -> Option<i64> {
    let payload = token.split('.').nth(1)?;
    let v: Value = serde_json::from_slice(&base64_decode(payload)?).ok()?;
    jnum(&v, &["exp"]).map(|e| e as i64)
}

fn token(http: &Http) -> Result<String> {
    let header = http.cookie_header("https://www.wrestle-universe.com/").unwrap_or_default();
    let tok = header
        .split(';')
        .find_map(|p| p.trim().strip_prefix("token="))
        .map(str::to_string)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| ExtractError::login("WRESTLE UNIVERSE: pass --cookies from a signed-in browser (the site's `token` cookie)"))?;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    match jwt_exp(&tok) {
        Some(exp) if exp > now => Ok(tok),
        Some(_) => Err(ExtractError::login("WRESTLE UNIVERSE: the token cookie has expired; refresh the site in the browser and export the cookies again")),
        None => Err(ExtractError::login("WRESTLE UNIVERSE: the token cookie is not a valid auth token")),
    }
}

/// A device id for the watch API, stable for this process (yt-dlp keeps a random UUID in its cache).
fn device_id() -> &'static str {
    static ID: OnceLock<String> = OnceLock::new();
    ID.get_or_init(|| {
        use sha2::{Digest, Sha256};
        let seed = format!("{:?}{}", std::time::SystemTime::now(), std::process::id());
        let h = Sha256::digest(seed.as_bytes());
        let x: String = h.iter().take(16).map(|b| format!("{b:02x}")).collect();
        format!("{}-{}-4{}-a{}-{}", &x[0..8], &x[8..12], &x[13..16], &x[17..20], &x[20..32])
    })
}

fn chapters(meta: &Value) -> Vec<Chapter> {
    meta["videoChapters"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| {
            let start = c["start"].as_i64()? as f64;
            Some(Chapter {
                start_time: start,
                end_time: c["end"].as_i64().map(|e| e as f64).unwrap_or(start),
                title: jstr(c, &["displayName"]).unwrap_or_default(),
            })
        })
        .collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (ppv, lang, id) = parse_url(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let path = if ppv { "events" } else { "videoEpisodes" };
    let meta = http
        .get_json(&format!("{API}/{path}/{id}?al={}", lang.as_deref().unwrap_or("ja")), &[("CA-CID", "")])
        .await
        .unwrap_or_default();
    let start = jnum(&meta, &[if ppv { "startTime" } else { "watchStartTime" }]).map(|t| t as i64);
    let mut m = Media {
        title: jstr(&meta, &["displayName"]).unwrap_or_else(|| id.clone()),
        id: id.clone(),
        extractor: if ppv { "wrestleuniverse:ppv" } else { "wrestleuniverse:vod" }.into(),
        webpage_url: url.to_string(),
        description: jstr(&meta, &["description"]),
        channel: jstr(&meta, &["labels", "group"]),
        timestamp: start,
        upload_date: start.map(date_from_unix),
        duration: if ppv {
            jnum(&meta, &["endedTime"]).zip(start).map(|(e, s)| e - s as f64)
        } else {
            jnum(&meta, &["duration"])
        },
        thumbnail: jstr(&meta, &["keyVisualUrl"]),
        chapters: chapters(&meta),
        uploader: meta["casts"].as_array().map(|c| c.iter().filter_map(|x| jstr(x, &["displayName"])).collect::<Vec<_>>().join(", ")).filter(|s| !s.is_empty()),
        ..Default::default()
    };
    if ppv {
        // The archive is only given out through the RSA-encrypted call (`:watchArchive` with a public key).
        token(http)?;
        return Err(ExtractError::parse("WRESTLE UNIVERSE: PPV archives come only through the RSA-encrypted API, which dx can't call (no RSA support)"));
    }
    let tok = token(http)?;
    let auth = format!("Bearer {tok}");
    let r = http
        .client()
        .post(format!("{API}/videoEpisodes/{id}:watch"))
        .header("Content-Type", "application/json;charset=utf-8")
        .header("CA-CID", "")
        .header("Authorization", &auth)
        .header("User-Agent", &http.user_agent)
        .body(json!({"deviceId": device_id()}).to_string())
        .send()
        .await
        .map_err(|e| ExtractError::new("NETWORK", e.to_string()))?;
    let status = r.status().as_u16();
    if status == 400 {
        return Err(ExtractError::parse("WRESTLE UNIVERSE: this video comes only through the RSA-encrypted API, which dx can't call (no RSA support)"));
    }
    if status == 401 || status == 403 {
        return Err(ExtractError::login("WRESTLE UNIVERSE: the session was refused; export fresh cookies"));
    }
    let data: Value = r.json().await.map_err(|_| ExtractError::parse("WRESTLE UNIVERSE: the watch answer is not JSON"))?;
    let Some(hls) = jstr(&data, &["protocolHls", "url"]).filter(|u| u.starts_with("http")) else {
        return Err(if data["canWatch"].as_bool() == Some(false) {
            ExtractError::login("WRESTLE UNIVERSE: this account does not have access to the requested content")
        } else {
            ExtractError::unavailable("WRESTLE UNIVERSE: no supported formats")
        });
    };
    let mut f = Format::hls("hls", &hls);
    if let Some(c) = data["signedCookies"].as_object() {
        let cookie: Vec<String> = c.iter().filter_map(|(k, v)| v.as_str().map(|v| format!("{k}={v}"))).collect();
        if !cookie.is_empty() {
            f = f.header("Cookie", &cookie.join("; "));
        }
    }
    m.formats = vec![f];
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_tokens() {
        assert_eq!(
            parse_url("https://www.wrestle-universe.com/en/videos/dp8mpjmcKfxzUhEHM2uFws"),
            Some((false, Some("en".into()), "dp8mpjmcKfxzUhEHM2uFws".into()))
        );
        assert_eq!(parse_url("https://www.wrestle-universe.com/lives/buH9ibbfhdJAY4GKZcEuJX"), Some((true, None, "buH9ibbfhdJAY4GKZcEuJX".into())));
        assert!(!matches("https://www.wrestle-universe.com/en/"));
        // {"alg":"none"}.{"exp":1700000000}.
        assert_eq!(jwt_exp("eyJhbGciOiJub25lIn0.eyJleHAiOjE3MDAwMDAwMDB9.x"), Some(1700000000));
        assert_eq!(device_id().len(), 36);
        let c = chapters(&json!({"videoChapters":[{"displayName":"Opening","start":0,"end":60},{"displayName":"x","start":null}]}));
        assert_eq!((c.len(), c[0].end_time), (1, 60.0));
    }
}
