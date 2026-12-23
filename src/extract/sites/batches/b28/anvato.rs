//! A copy of dx's Anvato code (`sites/anvato.rs`, private there) for FOX 9, whose web-player access key is one of
//! those yt-dlp signs with the key's published secret (`anvstk`, an MD5 of key, request id, server time and secret)
//! instead of the `default` stream token, which Anvato refuses for it.

use crate::extract::util::{date_from_unix, jnum, jstr, url_ext};
use crate::extract::{ExtractError, Format, Http, Media, Result, Subtitle};
use md5::{Digest, Md5};
use serde_json::{json, Value};
use std::collections::BTreeMap;

const API: &str = "https://tkx.mp.lura.live/rest/v2";
/// From Anvato's player script (anvplayer.min.js).
const AUTH_KEY: [u8; 8] = [0x31, 0xc2, 0x42, 0x84, 0x9e, 0x73, 0xa0, 0xce];

fn md5_hex(s: &str) -> String {
    Md5::digest(s.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

/// The `X-Anvato-Adst-Auth` value: the player "encrypts" the signed string with an 8-byte key through an AES
/// routine that, given so short a key, does no rounds at all — the first 8 bytes XORed with the key.
fn adst_auth(server_time: i64, video_url: &str) -> String {
    let input = format!("{server_time}~{}~{}", md5_hex(video_url), md5_hex(&server_time.to_string()));
    let bytes: Vec<u8> = input.bytes().zip(AUTH_KEY).map(|(a, b)| a ^ b).collect();
    b64(&bytes)
}

fn b64(b: &[u8]) -> String {
    const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::new();
    for ch in b.chunks(3) {
        let n = (ch[0] as u32) << 16 | (*ch.get(1).unwrap_or(&0) as u32) << 8 | *ch.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            s.push(if i <= ch.len() { A[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    s
}

fn jsonp(text: &str) -> Option<Value> {
    let (a, b) = (text.find('{')?, text.rfind('}')?);
    serde_json::from_str(text.get(a..=b)?).ok()
}

async fn video_json(http: &Http, key: &str, id: &str, secret: &str) -> Result<Value> {
    let enc = crate::extract::util::enc;
    let server_time = http
        .get_json(&format!("{API}/server_time?anvack={}", enc(key)), &[])
        .await
        .ok()
        .and_then(|v| jnum(&v, &["server_time"]))
        .map(|t| t as i64)
        .unwrap_or_else(|| std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0));
    let video_url = format!("{API}/mcp/video/{id}?anvack={key}");
    let nonce = md5_hex(&format!("{}{}", server_time, std::process::id()));
    let anvrid = &nonce[..30];
    let stk = md5_hex(&format!("{key}|{anvrid}|{server_time}|{secret}"));
    let body = json!({"api": {"anvrid": anvrid, "anvts": server_time, "anvstk": stk}});
    let url = format!("{video_url}&X-Anvato-Adst-Auth={}&rtyp=fp", enc(&adst_auth(server_time, &video_url)));
    let r = http
        .client()
        .post(&url)
        .header("User-Agent", &http.user_agent)
        .header("Content-Type", "application/json")
        .body(body.to_string())
        .send()
        .await
        .map_err(|e| ExtractError::new("NETWORK", format!("Anvato: {e}")))?;
    let status = r.status().as_u16();
    let text = r.text().await.map_err(|e| ExtractError::new("NETWORK", format!("Anvato: {e}")))?;
    let v = jsonp(&text).ok_or_else(|| ExtractError::new("HTTP_STATUS", format!("Anvato answered {status}")))?;
    if v.get("published_urls").is_none() {
        let why = jstr(&v, &["message"]).or_else(|| jstr(&v, &["error"])).unwrap_or_else(|| format!("status {status}"));
        return Err(if why.to_ascii_lowercase().contains("geo") {
            ExtractError::new("GEO_BLOCKED", format!("Anvato: {why}"))
        } else {
            ExtractError::unavailable(format!("Anvato: {why}"))
        });
    }
    Ok(v)
}

async fn formats_from(http: &Http, v: &Value) -> Vec<Format> {
    let mut out: Vec<Format> = Vec::new();
    for p in v["published_urls"].as_array().into_iter().flatten() {
        let Some(u) = jstr(p, &["embed_url"]).filter(|u| u.starts_with("http")) else { continue };
        let fmt = jstr(p, &["format"]).unwrap_or_default();
        let kbps = jnum(p, &["kbps"]).filter(|k| *k > 0.0);
        let ext = url_ext(&u).unwrap_or_default();
        match fmt.as_str() {
            "vtt" | "smil" => {}
            "m3u8" if kbps.is_some() => out.push(Format::hls(&format!("hls-{}", kbps.unwrap_or(0.0) as u64), &u)),
            _ if fmt == "m3u8-variant" || ext == "m3u8" => {
                // The link may answer with a session document naming the real master playlist.
                let master = match http.get_text(&u, &[]).await {
                    Ok((_, body)) if body.trim_start().starts_with('{') => serde_json::from_str::<Value>(&body).ok().and_then(|j| jstr(&j, &["master_m3u8"])),
                    Ok(_) => Some(u.clone()),
                    Err(_) => None,
                };
                if let Some(m) = master {
                    out.push(Format::hls("hls", &m));
                }
            }
            _ => {
                let cdn = jstr(p, &["cdn_name"]).unwrap_or_default().to_ascii_lowercase().replace(' ', "_");
                let id = if cdn.is_empty() { "http".to_string() } else { format!("http-{cdn}") };
                let mut f = Format::http(&id, &u, if ext.is_empty() { "mp4" } else { &ext });
                f.tbr = kbps;
                if fmt == "mp3" || ext == "mp3" {
                    f = f.audio_only("mp3");
                } else {
                    f.width = jnum(p, &["width"]).map(|x| x as u32);
                    f.height = jnum(p, &["height"]).map(|x| x as u32);
                }
                out.push(f);
            }
        }
    }
    out
}

/// The video `id` of access key `key`, signed with the key's `secret`.
pub async fn media(http: &Http, key: &str, id: &str, secret: &str) -> Result<Media> {
    let v = video_json(http, key, id, secret).await?;
    let formats = formats_from(http, &v).await;
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Anvato: no playable stream for this video"));
    }
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for c in v["captions"].as_array().into_iter().flatten() {
        let Some(u) = jstr(c, &["url"]) else { continue };
        let ext = match jstr(c, &["format"]).unwrap_or_default().as_str() {
            "SMPTE-TT" => "tt",
            "VTT" => "vtt",
            _ => "vtt",
        };
        subtitles.entry(jstr(c, &["language"]).unwrap_or_else(|| "en".into())).or_default().push(Subtitle { url: u, ext: ext.into(), name: None });
    }
    let ts = jnum(&v, &["ts_published"]).or_else(|| jnum(&v, &["ts_added"])).map(|t| t as i64).filter(|t| *t > 0);
    Ok(Media {
        id: id.to_string(),
        title: jstr(&v, &["def_title"]).unwrap_or_else(|| id.to_string()),
        extractor: "anvato".into(),
        webpage_url: format!("anvato:{key}:{id}"),
        description: jstr(&v, &["def_description"]),
        uploader: jstr(&v, &["mcp_id"]),
        duration: jnum(&v, &["duration"]).filter(|d| *d > 0.0),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnail: jstr(&v, &["src_image_url"]).or_else(|| jstr(&v, &["thumbnail"])),
        tags: jstr(&v, &["def_tags"]).map(|t| t.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()).unwrap_or_default(),
        formats,
        subtitles,
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signing() {
        assert_eq!(md5_hex("a"), "0cc175b9c0f1b6a831c399e269772661");
        assert_eq!(b64(b"abc"), "YWJj");
        assert_eq!(jsonp("cb({\"a\":1})").unwrap()["a"], 1);
        assert_eq!(adst_auth(1, "u").len(), 12);
    }
}
