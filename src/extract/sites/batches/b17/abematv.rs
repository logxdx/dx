//! ABEMA (`abema.tv/video/episode/<id>`, `/channels/<ch>/slots/<id>`, `/now-on-air/<channel>`) and its series pages
//! (`abema.tv/video/title/<id>[?s=<season>]`). A guest device token comes from `api.abema.io/v1/users` with the
//! application key secret the web player derives in the open (an HMAC-SHA256 chain over the device id and the hour).
//! ABEMA's HLS keys are delivered through its own obfuscated license scheme (`abematv-license://`), a DRM-style
//! protection dx doesn't break: such streams answer DRM_PROTECTED, and premium-only ones LOGIN_REQUIRED. Clear streams
//! are downloaded as usual. ABEMA plays only in Japan (GEO_BLOCKED elsewhere when the API says so).

use crate::extract::util::{date_from_unix, html_unescape, meta};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::{json, Value};

const SECRET: &[u8] = b"v+Gjs=25Aw5erR!J8ZuvRrCx*rGswhB&qdHd_SYerEWdU&a?3DzN9BRbp5KwY4hEmcj5#fykMjJ=AuWz5GSMY-d@H7DMEh3M@9n2G552Us$$k9cD=3TxwWe86!x#Zyhe";

#[derive(Debug, PartialEq)]
enum Kind {
    /// (`now-on-air` | `episode` | `slots`, id).
    Video(String, String),
    /// (series id, season id).
    Title(String, Option<String>),
}

fn kind(url: &str) -> Option<Kind> {
    if let Some(c) = crate::extract::util::regex_cached(r"^https?://abema\.tv/video/title/([^?/#]+)/?(?:\?(?:[^#]+&)?s=([^&#]+))?").ok()?.captures(url) {
        return Some(Kind::Title(c[1].to_string(), c.get(2).map(|m| m.as_str().to_string())));
    }
    let c = crate::extract::util::regex_cached(r"^https?://abema\.tv/(now-on-air|video/episode|channels/.+?/slots)/([^?/#]+)").ok()?.captures(url)?;
    let ty = c[1].rsplit('/').next().unwrap_or("").to_string();
    Some(Kind::Video(ty, c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn b64url(b: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for ch in b.chunks(3) {
        let n = (ch[0] as u32) << 16 | (*ch.get(1).unwrap_or(&0) as u32) << 8 | *ch.get(2).unwrap_or(&0) as u32;
        for i in 0..=ch.len() {
            out.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
    }
    out
}

/// The `applicationKeySecret` for `device_id` at Unix time `now` (yt-dlp's `_generate_aks`).
fn aks(device_id: &str, now: u64) -> String {
    use super::common::hmac_sha256;
    let ts = (now / 3600 + 1) * 3600;
    let ymd = date_from_unix(ts as i64);
    let month: u32 = ymd[4..6].parse().unwrap_or(1);
    let mday: u32 = ymd[6..8].parse().unwrap_or(1);
    let hour = ((ts % 86400) / 3600) as u32;
    let mut tmp = hmac_sha256(SECRET, SECRET);
    let mix = |tmp: &mut [u8; 32], n: u32| {
        for _ in 0..n {
            *tmp = hmac_sha256(SECRET, tmp.as_slice());
        }
    };
    let twist = |tmp: &mut [u8; 32], nonce: &[u8]| {
        let mut m = b64url(tmp.as_slice()).into_bytes();
        m.extend_from_slice(nonce);
        *tmp = hmac_sha256(SECRET, &m);
    };
    mix(&mut tmp, month);
    twist(&mut tmp, device_id.as_bytes());
    mix(&mut tmp, mday % 5);
    twist(&mut tmp, ts.to_string().as_bytes());
    mix(&mut tmp, hour % 5);
    b64url(&tmp)
}

async fn device_token(http: &Http) -> Result<String> {
    let id = super::common::uuid4();
    let body = json!({"deviceId": id, "applicationKeySecret": aks(&id, super::common::now())});
    let r = http.post_json("https://api.abema.io/v1/users", &body, &[]).await.map_err(geo)?;
    r["token"].as_str().map(str::to_string).ok_or_else(|| ExtractError::parse("ABEMA: no device token"))
}

fn geo(e: ExtractError) -> ExtractError {
    if e.code == "HTTP_FORBIDDEN" {
        ExtractError::new("GEO_BLOCKED", "ABEMA: this plays only in Japan")
    } else {
        e
    }
}

async fn api(http: &Http, token: &str, path: &str) -> Result<Value> {
    let auth = format!("bearer {token}");
    http.get_json(&format!("https://api.abema.io/{path}"), &[("Authorization", &auth)]).await.map_err(geo)
}

/// Whether the HLS stream (master or media playlist) is keyed through ABEMA's license scheme.
async fn license_keyed(http: &Http, m3u8: &str) -> Result<bool> {
    let (_, text) = http.get_text(m3u8, &[]).await.map_err(geo)?;
    if text.contains("abematv-license://") {
        return Ok(true);
    }
    // A master playlist: look at its first variant.
    if let Some(v) = text.lines().find(|l| !l.is_empty() && !l.starts_with('#')) {
        let v = crate::extract::util::url_join(m3u8, v);
        if let Ok((_, t)) = http.get_text(&v, &[]).await {
            return Ok(t.contains("abematv-license://"));
        }
    }
    Ok(false)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Video(ty, id) => video(http, url, &ty, &id).await,
        Kind::Title(id, season) => title(http, url, &id, season.as_deref()).await,
    }
}

async fn video(http: &Http, url: &str, ty: &str, id: &str) -> Result<Extracted> {
    let token = device_token(http).await?;
    let page = http.get_text(url, &[]).await.map(|(_, h)| h).unwrap_or_default();
    let og_title = meta(&page, &["og:title"]);
    let title: Option<String>;
    let mut description = meta(&page, &["description", "og:description"]);
    let mut series: Option<String> = None;
    let (m3u8, is_live, free) = match ty {
        "now-on-air" => {
            let mut u = "https://api.abema.io/v1/channels".to_string();
            if id == "news-global" {
                u.push_str("?division=1");
            }
            let chans = http.get_json(&u, &[]).await.map_err(geo)?;
            let ch = chans["channels"].as_array().into_iter().flatten().find(|c| c["id"] == id).ok_or_else(|| ExtractError::unavailable(format!("ABEMA: no on-air channel {id}")))?;
            title = ch["name"].as_str().map(str::to_string);
            (ch["playback"]["hls"].as_str().unwrap_or_default().to_string(), true, true)
        }
        "episode" => {
            let p = api(http, &token, &format!("v1/video/programs/{id}")).await?;
            title = p["episode"]["title"].as_str().map(str::to_string);
            series = p["series"]["title"].as_str().map(str::to_string);
            if let Some(d) = p["episode"]["content"].as_str() {
                description = Some(d.to_string());
            }
            (format!("https://vod-abematv.akamaized.net/program/{id}/playlist.m3u8"), false, p["label"]["free"].as_bool() == Some(true))
        }
        _ => {
            let s = api(http, &token, &format!("v1/media/slots/{id}")).await?;
            title = s["slot"]["title"].as_str().map(str::to_string);
            if let Some(d) = s["slot"]["content"].as_str() {
                description = Some(d.to_string());
            }
            (format!("https://vod-abematv.akamaized.net/slot/{id}/playlist.m3u8"), false, s["slot"]["flags"]["timeshiftFree"].as_bool() == Some(true))
        }
    };
    if m3u8.is_empty() {
        return Err(ExtractError::unavailable("ABEMA gave no stream"));
    }
    if !free {
        return Err(ExtractError::login("ABEMA: this is a premium-only stream (ABEMA Premium sign-in needed)"));
    }
    if license_keyed(http, &m3u8).await? {
        return Err(ExtractError::drm("ABEMA"));
    }
    let title = match (series, title) {
        (Some(s), Some(t)) if !t.contains(&s) => format!("{s} {t}"),
        (_, Some(t)) => t,
        (s, None) => s.or(og_title).unwrap_or_else(|| id.to_string()),
    };
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title: html_unescape(&title),
        extractor: "AbemaTV".into(),
        webpage_url: url.to_string(),
        description,
        thumbnail: meta(&page, &["og:image"]).map(|t| t.split('?').next().unwrap_or(&t).to_string()),
        is_live: Some(is_live),
        formats: vec![Format::hls("hls", &m3u8)],
        ..Default::default()
    }))
}

async fn title(http: &Http, url: &str, id: &str, season: Option<&str>) -> Result<Extracted> {
    const N: usize = 25;
    let token = device_token(http).await?;
    let info = api(http, &token, &format!("v1/video/series/{id}")).await?;
    let version = info["version"].as_str().map(str::to_string).unwrap_or_else(|| info["version"].to_string());
    let mut entries = Vec::new();
    for page in 0..200 {
        let mut path = format!("v1/video/series/{id}/programs?seriesVersion={version}&offset={}&order=seq&limit={N}", page * N);
        if let Some(s) = season {
            path.push_str(&format!("&seasonId={s}"));
        }
        let d = api(http, &token, &path).await?;
        let progs: Vec<&Value> = d["programs"].as_array().into_iter().flatten().filter(|p| p["id"].is_string()).collect();
        for p in &progs {
            let pid = p["id"].as_str().unwrap_or_default();
            entries.push(Entry {
                url: format!("https://abema.tv/video/episode/{pid}"),
                id: Some(pid.to_string()),
                title: p["episode"]["title"].as_str().map(str::to_string),
                duration: p["info"]["duration"].as_f64(),
                ..Default::default()
            });
        }
        if progs.len() < N {
            break;
        }
    }
    Ok(Extracted::Playlist(Playlist {
        id: id.to_string(),
        title: info["title"].as_str().unwrap_or(id).to_string(),
        extractor: "AbemaTVTitle".into(),
        webpage_url: url.to_string(),
        entries,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds() {
        assert_eq!(kind("https://abema.tv/video/episode/194-25_s2_p1"), Some(Kind::Video("episode".into(), "194-25_s2_p1".into())));
        assert_eq!(kind("https://abema.tv/channels/anime-live2/slots/E8tvAnMJ7a9a5d"), Some(Kind::Video("slots".into(), "E8tvAnMJ7a9a5d".into())));
        assert_eq!(kind("https://abema.tv/now-on-air/abema-anime"), Some(Kind::Video("now-on-air".into(), "abema-anime".into())));
        assert_eq!(kind("https://abema.tv/video/title/90-1887"), Some(Kind::Title("90-1887".into(), None)));
        assert_eq!(
            kind("https://abema.tv/video/title/26-2mzbynr-cph?s=26-2mzbynr-cph_s40"),
            Some(Kind::Title("26-2mzbynr-cph".into(), Some("26-2mzbynr-cph_s40".into())))
        );
        assert_eq!(kind("https://abema.tv/"), None);
    }

    #[test]
    fn key_secret() {
        // Python: base64.urlsafe_b64encode(b'\xfb\xff\x01').rstrip(b'=')
        assert_eq!(b64url(&[0xfb, 0xff, 0x01]), "-_8B");
        assert_eq!(b64url(b"ab"), "YWI");
        let a = aks("00000000-0000-4000-8000-000000000000", 1_700_000_000);
        assert_eq!(a, "oW6Ki7Xbn5uOKo5l_iwjGnrlrdRZFtQrWbxT-7FIGok");
        assert_eq!(aks("00000000-0000-4000-8000-000000000000", 1_735_680_000), "oJhVezPkjt-GU41PjVPfH4xbg4EMzNivViHdQP2cKy8");
        assert_eq!(a, aks("00000000-0000-4000-8000-000000000000", 1_700_000_100));
    }
}
