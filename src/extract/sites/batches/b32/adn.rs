//! ADN, Animation Digital Network (`animationdigitalnetwork.com/[de/]video/<show>/<episode id>[-slug]` episodes and
//! `.../video/<show id>-<slug>` show pages). The player configuration gives a refresh token; the links API wants
//! `X-Player-Token`, the JSON `{k, t}` (a random key and the access token) RSA-encrypted (PKCS#1 v1.5) with the public
//! key the web player ships, as yt-dlp does. Subtitles come AES-CBC-encrypted under that random key plus the player's
//! fixed half; they are decrypted here into WebVTT (`data:` links). France/Germany and nearby only (GEO_BLOCKED
//! elsewhere); most episodes need a subscription (LOGIN_REQUIRED; pass `--cookies`, or a session's bearer token with
//! `--add-header "Authorization:Bearer <token>"`).

use super::common::{base64_encode, get_json_lenient, mod_pow, rand_str, rand_u64, re, unhex};
use crate::extract::util::{base64_decode, jnum, jstr, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle};
use serde_json::{json, Value};
use std::sync::OnceLock;

const API: &str = "https://gw.api.animationdigitalnetwork.fr/";
const RSA_N: &str = "9B42B08905199A5CCE2026274399CA560ECB209EE9878A708B1C0812E1BB8CB5D1FB7441861147C1A1F2F3A0476DD63A9CAC20D3E983613346850AA6CB38F16DC7D720FD7D86FC6E5B3D5BBC72E14CD0BF9E869F2CEA2CCAD648F1DCE38F1FF916CEFB2D339B64AA0264372344BC775E265E8A852F88144AB0BD9AA06C1A4ABB";
/// The fixed second half of the subtitle key, from the player script.
const SUB_KEY_TAIL: &str = "7fac1178830cfe0c";

/// (language, episode id).
fn episode(url: &str) -> Option<(Option<String>, String)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"^https?://(?:www\.)?animationdigitalnetwork\.com/(?:(de)/)?video/[^/?#]+/(\d+)").captures(url)?;
    Some((c.get(1).map(|m| m.as_str().to_string()), c[2].to_string()))
}

/// (language, show slug) of a show page.
fn show(url: &str) -> Option<(Option<String>, String)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"^https?://(?:www\.)?animationdigitalnetwork\.com/(?:(de)/)?video/(\d+)[^/?#]*/?(?:$|[#?])").captures(url)?;
    Some((c.get(1).map(|m| m.as_str().to_string()), c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    episode(url).is_some() || show(url).is_some()
}

/// `{"k": key, "t": token}` padded (EME-PKCS1-v1_5, random non-zero bytes) and RSA-encrypted, base64.
fn player_token(key: &str, token: &str) -> String {
    let n = unhex(RSA_N).unwrap_or_default();
    let size = n.len();
    let msg = json!({"k": key, "t": token}).to_string().into_bytes();
    let pad_len = size.saturating_sub(msg.len() + 3);
    let mut padded = vec![0u8, 2];
    padded.extend((0..pad_len).map(|_| (rand_u64() % 255 + 1) as u8));
    padded.push(0);
    padded.extend(&msg);
    base64_encode(&mod_pow(&padded, &[1, 0, 1], &n, size), false)
}

/// The subtitles answer (24 characters of base64 IV, then base64 ciphertext) decrypted with `key` + the fixed tail.
fn decrypt_subs(enc: &str, key: &str) -> Option<Value> {
    use aes::cipher::{block_padding::Pkcs7, BlockDecryptMut, KeyIvInit};
    let iv = base64_decode(enc.get(..24)?)?;
    let data = base64_decode(enc.get(24..)?)?;
    let k = unhex(&format!("{key}{SUB_KEY_TAIL}"))?;
    let plain = cbc::Decryptor::<aes::Aes128>::new_from_slices(&k, &iv).ok()?.decrypt_padded_vec_mut::<Pkcs7>(&data).ok()?;
    serde_json::from_slice(&plain).ok()
}

fn vtt_time(s: f64) -> String {
    let ms = (s * 1000.0).round() as u64;
    format!("{:02}:{:02}:{:02}.{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000)
}

/// One WebVTT file per language of the decrypted subtitles (`vostf` is French, `vostde` German).
fn subs_to_vtt(subs: &Value) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (lang, cues) in subs.as_object().into_iter().flatten() {
        let mut vtt = String::from("WEBVTT\n");
        for c in cues.as_array().into_iter().flatten() {
            let (Some(start), Some(end), Some(text)) = (jnum(c, &["startTime"]), jnum(c, &["endTime"]), c["text"].as_str()) else { continue };
            let pos = match c["positionAlign"].as_str() {
                Some("start") => " align:start",
                Some("end") => " align:end",
                _ => "",
            };
            let line = match c["lineAlign"].as_str() {
                Some("middle") => " line:50%",
                Some("end") => " line:0",
                _ => "",
            };
            vtt.push_str(&format!("\n{} --> {}{pos}{line}\n{}\n", vtt_time(start), vtt_time(end), text.trim_end()));
        }
        let lang = match lang.as_str() {
            "vostf" => "fr".to_string(),
            "vostde" => "de".to_string(),
            l => l.to_string(),
        };
        out.push((lang, vtt));
    }
    out
}

fn headers(lang: &Option<String>, http: &Http) -> Vec<(&'static str, String)> {
    let mut h = vec![("X-Target-Distribution", lang.clone().unwrap_or_else(|| "fr".into()))];
    if http.extra_headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("authorization")) {
        h.push(("X-Profile-ID", "1".into()));
    }
    h
}

fn api_error(status: u16, v: &Value, what: &str) -> ExtractError {
    let msg = jstr(v, &["message"]).unwrap_or_default();
    let code = jstr(v, &["code"]).unwrap_or_default();
    if code == "player-bad-geolocation-country" || msg.contains("pas accessible depuis votre pays") || msg.contains("not available in your country") {
        return ExtractError::new("GEO_BLOCKED", format!("ADN: {msg} (it plays only in France, Germany and nearby countries; try --proxy)"));
    }
    match status {
        401 | 403 => ExtractError::login(format!("ADN: {what} refused ({status}{}); a subscription may be needed", if msg.is_empty() { String::new() } else { format!(": {msg}") })),
        404 => ExtractError::unavailable(format!("ADN: {what} not found")),
        _ => ExtractError::new("HTTP_STATUS", format!("ADN: {what} answered {status} {msg}")),
    }
}

async fn video(http: &Http, url: &str, lang: Option<String>, id: &str) -> Result<Extracted> {
    let h = headers(&lang, http);
    let hr: Vec<(&str, &str)> = h.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let base = format!("{API}player/video/{id}/");
    let (st, cfg) = get_json_lenient(http, &format!("{base}configuration"), &hr).await?;
    if st >= 400 {
        return Err(api_error(st, &cfg, "the player configuration"));
    }
    let options = &cfg["player"]["options"];
    let user = &options["user"];
    if user["hasAccess"].as_bool() != Some(true) {
        if let Some(start) = jstr(options, &["video", "startDate"]) {
            if unix_from_iso(&start).unwrap_or(0) > super::common::now_secs() {
                return Err(ExtractError::unavailable(format!("ADN: this video is not available yet (release date {start})")));
            }
        }
        return Err(ExtractError::login("ADN: this video needs a subscription (pass --cookies)"));
    }
    let refresh_url = jstr(user, &["refreshTokenUrl"]).unwrap_or_else(|| format!("{API}player/refresh/token"));
    let refresh = jstr(user, &["refreshToken"]).ok_or_else(|| ExtractError::parse("ADN: no refresh token in the player configuration"))?;
    let tok = http.post_empty(&refresh_url, &[("X-Player-Refresh-Token", refresh.as_str())]).await?;
    let token = jstr(&tok, &["token"]).ok_or_else(|| ExtractError::parse("ADN: no access token"))?;
    let links_url = jstr(options, &["video", "url"]).unwrap_or_else(|| format!("{base}link"));
    let sep = if links_url.contains('?') { '&' } else { '?' };
    let links_url = format!("{links_url}{sep}freeWithAds=true&adaptive=false&withMetadata=true&source=Web");
    let key = rand_str("0123456789abcdef", 16);
    let mut links = Value::Null;
    for _ in 0..3 {
        let auth = player_token(&key, &token);
        let mut hh = hr.clone();
        hh.push(("X-Player-Token", auth.as_str()));
        let (st, v) = get_json_lenient(http, &links_url, &hh).await?;
        if st == 401 {
            // Goes away with another random padding.
            continue;
        }
        if st >= 400 {
            return Err(api_error(st, &v, "the links API"));
        }
        links = v;
        break;
    }
    if links.is_null() {
        return Err(ExtractError::parse("ADN: the links API kept refusing the player token"));
    }
    let metas = &links["metadata"];
    let title = jstr(metas, &["title"]).ok_or_else(|| ExtractError::parse("ADN: no title"))?;
    let mut formats = Vec::new();
    for (fid, qualities) in links["links"]["streaming"].as_object().into_iter().flatten() {
        for (quality, lb) in qualities.as_object().into_iter().flatten() {
            let Some(lb) = lb.as_str() else { continue };
            let Ok((_, loc)) = get_json_lenient(http, lb, &hr).await else { continue };
            let Some(m3u8) = jstr(&loc, &["location"]) else { continue };
            let mut f = Format::hls(&format!("{fid}-{quality}"), &m3u8);
            f.language = match fid.as_str() {
                "vf" => Some("fr".into()),
                "vde" => Some("de".into()),
                _ => None,
            };
            f.format_note = Some(fid.clone());
            formats.push(f);
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::login("ADN: this video needs a subscription (pass --cookies)"));
    }
    let extra = get_json_lenient(http, &format!("{API}video/{id}"), &hr).await.map(|(_, v)| v["video"].clone()).unwrap_or(Value::Null);
    let mut media = Media {
        id: id.to_string(),
        title,
        extractor: "ADN".into(),
        webpage_url: url.to_string(),
        description: jstr(metas, &["summary"]).or_else(|| jstr(&extra, &["summary"])).map(|s| s.trim().to_string()),
        duration: jnum(&links, &["video", "duration"]).or_else(|| jnum(&extra, &["duration"])),
        upload_date: jstr(&extra, &["releaseDate"]).and_then(|d| crate::extract::util::date_from_iso(&d)),
        formats,
        ..Default::default()
    };
    if let Some(sub_url) = jstr(&links, &["links", "subtitles", "all"]) {
        if let Ok((_, body)) = http.get_text(&sub_url, &[]).await {
            let body = match serde_json::from_str::<Value>(&body).ok().and_then(|v| jstr(&v, &["location"])) {
                Some(loc) => http.get_text(&loc, &[("Origin", "https://animationdigitalnetwork.fr")]).await.map(|(_, b)| b).unwrap_or_default(),
                None => body,
            };
            if let Some(subs) = decrypt_subs(body.trim(), &key) {
                for (lang, vtt) in subs_to_vtt(&subs) {
                    let data = format!("data:text/vtt;base64,{}", base64_encode(vtt.as_bytes(), false));
                    media.subtitles.entry(lang).or_default().push(Subtitle { url: data, ext: "vtt".into(), name: None });
                }
            }
        }
    }
    Ok(Extracted::Video(media))
}

async fn season(http: &Http, url: &str, lang: Option<String>, slug: &str) -> Result<Extracted> {
    let h = headers(&lang, http);
    let hr: Vec<(&str, &str)> = h.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let (st, s) = get_json_lenient(http, &format!("{API}show/{slug}/"), &hr).await?;
    if st >= 400 {
        return Err(api_error(st, &s, "the show API"));
    }
    let show = &s["show"];
    let show_id = jstr(show, &["id"]).ok_or_else(|| ExtractError::parse("ADN: no show id"))?;
    let eps = http.get_json(&format!("{API}video/show/{show_id}?order=asc&limit=-1"), &hr).await?;
    let prefix = match &lang {
        Some(l) => format!("https://animationdigitalnetwork.com/{l}/video/{slug}"),
        None => format!("https://animationdigitalnetwork.com/video/{slug}"),
    };
    let entries = eps["videos"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| {
            let id = jstr(v, &["id"])?;
            Some(Entry { url: format!("{prefix}/{id}"), id: Some(id), title: jstr(v, &["name"]).or_else(|| jstr(v, &["title"])), ..Default::default() })
        })
        .collect();
    Ok(Extracted::Playlist(Playlist {
        id: show_id.clone(),
        title: jstr(show, &["title"]).unwrap_or(show_id),
        extractor: "ADNSeason".into(),
        webpage_url: url.to_string(),
        entries,
        ..Default::default()
    }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some((lang, id)) = episode(url) {
        return video(http, url, lang, &id).await;
    }
    let (lang, slug) = show(url).ok_or_else(|| ExtractError::unsupported(url))?;
    season(http, url, lang, &slug).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(episode("https://animationdigitalnetwork.com/video/558-fruits-basket/9841-episode-1-a-ce-soir"), Some((None, "9841".into())));
        assert_eq!(episode("https://animationdigitalnetwork.com/de/video/973-the-eminence-in-shadow/23550-folge-1"), Some((Some("de".into()), "23550".into())));
        assert_eq!(show("https://animationdigitalnetwork.com/video/911-tokyo-mew-mew-new"), Some((None, "911".into())));
        assert!(show("https://animationdigitalnetwork.com/video/558-fruits-basket/9841-episode-1-a-ce-soir").is_none());
        assert!(!matches("https://animationdigitalnetwork.com/catalog"));
    }

    #[test]
    fn token_is_rsa_sized() {
        let t = player_token("0123456789abcdef", "tok");
        assert_eq!(base64_decode(&t).map(|b| b.len()), Some(128));
    }

    #[test]
    fn subtitles_round_trip() {
        use aes::cipher::{block_padding::Pkcs7, BlockEncryptMut, KeyIvInit};
        let key = "0123456789abcdef";
        let plain = br#"{"vostf":[{"startTime":1.5,"endTime":3.25,"text":"Bonjour","positionAlign":"start","lineAlign":"end"}]}"#;
        let k = unhex(&format!("{key}{SUB_KEY_TAIL}")).unwrap();
        let iv = [7u8; 16];
        let ct = cbc::Encryptor::<aes::Aes128>::new_from_slices(&k, &iv).unwrap().encrypt_padded_vec_mut::<Pkcs7>(plain);
        let enc = format!("{}{}", base64_encode(&iv, false), base64_encode(&ct, false));
        let subs = decrypt_subs(&enc, key).unwrap();
        let v = subs_to_vtt(&subs);
        assert_eq!(v[0].0, "fr");
        assert!(v[0].1.contains("00:00:01.500 --> 00:00:03.250 align:start line:0\nBonjour"));
    }
}
