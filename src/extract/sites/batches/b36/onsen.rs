//! 音泉 onsen.ag internet radio (`www.onsen.ag/program/<name>`, `share.onsen.ag/program/<name>?c=<base64 id>`): the
//! web API (with the web app's `X-Client: onsen-web` header) lists a program's episodes; `c` picks one episode (its id
//! in URL-safe base64), whose HLS stream plays with the site as Referer. Without `c` the program is a playlist of
//! its episodes. Premium-only episodes have no stream: LOGIN_REQUIRED (a supporter's `--cookies` unlock them).

use super::common::{clean_html, re, search};
use crate::extract::util::{base64_decode, jnum, jstr, query_param};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;
use std::sync::OnceLock;

const BASE: &str = "https://www.onsen.ag";

fn program_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:share|www)\.onsen\.ag/program/([^/?#]+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    program_id(url).is_some()
}

/// The episode id in URL-safe base64, as the share links carry it (`10462` -> `MTA0NjI=`).
fn encode_id(id: u64) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let b = id.to_string().into_bytes();
    let mut out = String::new();
    for ch in b.chunks(3) {
        let n = (ch[0] as u32) << 16 | (*ch.get(1).unwrap_or(&0) as u32) << 8 | *ch.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= ch.len() {
                out.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn decode_id(c: &str) -> Option<u64> {
    String::from_utf8(base64_decode(c)?).ok()?.trim().parse().ok()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let program = program_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let hdr = [("X-Client", "onsen-web"), ("Referer", "https://www.onsen.ag/")];
    let (status, programs) = http.get_json_status(&format!("{BASE}/web_api/programs/{program}"), &hdr).await?;
    if status == 404 {
        return Err(ExtractError::unavailable("onsen: no such program"));
    }
    if programs["isBot"].as_bool() == Some(true) {
        return Err(ExtractError::blocked("onsen.ag"));
    }
    if status >= 400 {
        return Err(ExtractError::new("HTTP_STATUS", format!("onsen: the program API answered {status}")));
    }
    let series = jstr(&programs, &["program_info", "title"]).map(|t| clean_html(&t));
    let contents: Vec<&Value> = programs["contents"].as_array().into_iter().flatten().filter(|c| c["id"].is_number()).collect();
    let Some(c) = query_param(url, "c") else {
        let entries = contents
            .iter()
            .map(|c| {
                let id = jnum(c, &["id"]).unwrap_or(0.0) as u64;
                Entry {
                    url: format!("{BASE}/program/{program}?c={}", encode_id(id)),
                    id: Some(id.to_string()),
                    title: jstr(c, &["title"]).map(|t| clean_html(&t)),
                    duration: None,
                    uploader: None,
                }
            })
            .collect();
        return Ok(Extracted::Playlist(Playlist {
            title: series.unwrap_or_else(|| program.clone()),
            id: program,
            extractor: "onsen".into(),
            webpage_url: url.to_string(),
            uploader: None,
            entries,
        }));
    };
    let raw = decode_id(&c).ok_or_else(|| ExtractError::parse("onsen: bad episode id in the link"))?;
    let ep = contents
        .iter()
        .find(|e| jnum(e, &["id"]).map(|i| i as u64) == Some(raw))
        .ok_or_else(|| ExtractError::unavailable("onsen: this program is no longer available"))?;
    let m3u8 = jstr(ep, &["streaming_url"])
        .filter(|u| u.starts_with("http"))
        .ok_or_else(|| ExtractError::login("onsen: this program is only available for premium supporters; pass --cookies from a signed-in browser"))?;
    let date = search(&m3u8, &[&format!(r"{}0?(\d{{6}})", regex::escape(&program))]).map(|d| format!("20{d}"));
    let mut f = Format::hls("hls", &m3u8).header("Referer", "https://www.onsen.ag/");
    if jstr(ep, &["media_type"]).as_deref() == Some("sound") {
        f.vcodec = Some("none".into());
        f.ext = "m4a".into();
    }
    let display = encode_id(raw);
    let mut tags: Vec<String> = programs["program_info"]["hashtag_list"]
        .as_array()
        .map(|a| a.iter().filter_map(|t| t.as_str().map(str::to_string)).filter(|t| !t.is_empty()).collect())
        .unwrap_or_default();
    tags.dedup();
    let thumb = jstr(ep, &["poster_image_url"]).map(|u| u.split('?').next().unwrap_or(&u).to_string());
    let cast: Vec<String> = programs["performers"]
        .as_array()
        .into_iter()
        .flatten()
        .chain(ep["guests"].as_array().into_iter().flatten())
        .filter_map(|p| jstr(p, &["name"]))
        .collect();
    Ok(Extracted::Video(Media {
        id: raw.to_string(),
        title: jstr(ep, &["title"]).map(|t| clean_html(&t)).unwrap_or_else(|| raw.to_string()),
        extractor: "onsen".into(),
        webpage_url: format!("{BASE}/program/{program}?c={display}"),
        description: jstr(&programs, &["program_info", "description"]).map(|d| clean_html(&d)).filter(|d| !d.is_empty()),
        uploader: (!cast.is_empty()).then(|| cast.join(", ")),
        channel: series,
        channel_id: jstr(&programs, &["directory_name"]),
        upload_date: date,
        thumbnail: thumb,
        tags,
        formats: vec![f],
        http_headers: [("Referer".to_string(), "https://www.onsen.ag/".to_string())].into_iter().collect(),
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_ids() {
        assert_eq!(program_id("https://share.onsen.ag/program/onsenking?p=90&c=MTA0NjI").as_deref(), Some("onsenking"));
        assert_eq!(program_id("https://www.onsen.ag/program/uma").as_deref(), Some("uma"));
        assert!(!matches("https://www.onsen.ag/"));
        assert_eq!(encode_id(10462), "MTA0NjI=");
        assert_eq!(encode_id(18001), "MTgwMDE=");
        assert_eq!(decode_id("MTA0NjI"), Some(10462));
        assert_eq!(decode_id("MTgwMDE="), Some(18001));
    }
}
