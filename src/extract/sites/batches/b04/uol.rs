//! UOL (`mais.uol.com.br/view/<id>`, `tvuol.uol.com.br/video/<slug>-<code>`, UOL's player links with `mediaId=`,
//! Band's `band.uol.com.br` video pages): the UOL media API gives the video's details and the croupier API its
//! files (MP4 per quality, and an HLS playlist whose every request carries the same signing query).

use crate::extract::util::{date_from_unix, enc, jnum, jstr, parse_duration, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

fn video_id(url: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"^https?://(?:.+?\.)?uol\.com\.br/.*?(?:(?:mediaId|v)=|view/(?:[a-z0-9]+/)?|video(?:=|/(?:\d{4}/\d{2}/\d{2}/)?))(\d+|[\w-]+-[A-Z0-9]+)").unwrap()
    });
    re.captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// Higher is better: UOL's quality names in order.
fn quality(id: &str) -> i32 {
    ["mobile", "WEBM", "360p", "720p", "1080p"].iter().position(|q| *q == id).map(|p| p as i32).unwrap_or(-1)
}

/// The signing query every request for format `f` carries.
fn sign_query(f: &Value, ver: i64) -> String {
    let mut q = format!("ver={ver}&r={}", enc("http://mais.uol.com.br"));
    for k in ["token", "sign"] {
        if let Some(v) = jstr(f, &[k]).filter(|v| !v.is_empty()) {
            q.push_str(&format!("&{k}={}", enc(&v)));
        }
    }
    q
}

fn formats_from(list: &Value, ver: i64) -> Vec<Format> {
    let mut out = Vec::new();
    let Some(m) = list.as_object() else { return out };
    for (id, f) in m {
        if !f.is_object() {
            continue;
        }
        let Some(u) = jstr(f, &["url"]).or_else(|| jstr(f, &["secureUrl"])).filter(|u| u.starts_with("http")) else { continue };
        let q = sign_query(f, ver);
        let full = format!("{u}{}{q}", if u.contains('?') { "&" } else { "?" });
        if id == "HLS" {
            let mut h = Format::hls("hls", &full);
            h.segment_query = Some(q);
            out.push(h);
            continue;
        }
        let mut fm = Format::http(id, &full, if id == "WEBM" { "webm" } else { "mp4" });
        fm.preference = Some(quality(id));
        fm.height = id.strip_suffix('p').and_then(|h| h.parse().ok());
        out.push(fm);
    }
    out
}

fn media_from(item: &Value, formats: Vec<Format>, url: &str) -> Media {
    let id = jnum(item, &["mediaId"]).map(|n| (n as u64).to_string()).or_else(|| jstr(item, &["mediaId"])).unwrap_or_default();
    let thumbnails: Vec<Thumbnail> = ["Small", "Medium", "Wmedium", "Large", "Wlarge", "Xlarge"]
        .iter()
        .filter_map(|q| jstr(item, &[&format!("thumb{q}")]))
        .map(|url| Thumbnail { url, width: None, height: None })
        .collect();
    // `2016-08-05 15:31:00 -0300`.
    let ts = jstr(item, &["publishDate"]).and_then(|d| {
        let mut parts = d.split_whitespace();
        let (date, time, off) = (parts.next()?, parts.next().unwrap_or("00:00:00"), parts.next().unwrap_or("+0000"));
        let off = if off.len() == 5 { format!("{}:{}", &off[..3], &off[3..]) } else { off.to_string() };
        unix_from_iso(&format!("{date}T{time}{off}"))
    });
    Media {
        title: jstr(item, &["title"]).unwrap_or_else(|| id.clone()),
        id,
        extractor: "uol.com.br".into(),
        webpage_url: url.to_string(),
        description: jstr(item, &["description"]),
        duration: jstr(item, &["duration"]).and_then(|d| parse_duration(&d)).or_else(|| jnum(item, &["duration"])),
        view_count: jnum(item, &["viewsQtty"]).map(|v| v as u64),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        tags: item["tags"].as_array().into_iter().flatten().filter_map(|t| jstr(t, &["description"])).collect(),
        thumbnail: thumbnails.last().map(|t| t.url.clone()),
        thumbnails,
        formats,
        ..Default::default()
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (status, d) = http.get_json_status(&format!("https://api.mais.uol.com.br/apiuol/v3/media/detail/{id}"), &[]).await?;
    let item = d.get("item").filter(|i| i.is_object()).ok_or_else(|| {
        ExtractError::unavailable(if status == 404 { format!("UOL: video {id} not found") } else { format!("UOL: no video {id} (HTTP {status})") })
    })?;
    let media_id = jnum(item, &["mediaId"]).map(|n| (n as u64).to_string()).unwrap_or(id);
    let ver = jnum(item, &["revision"]).map(|v| v as i64).unwrap_or(2);
    let list = http.get_json(&format!("https://croupier.mais.uol.com.br/v3/formats/{media_id}/jsonp"), &[]).await?;
    let formats = formats_from(&list, ver);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("UOL: no playable file for this video"));
    }
    Ok(Extracted::Video(media_from(item, formats, url)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_formats() {
        let id = |u: &str| video_id(u);
        assert_eq!(id("http://player.mais.uol.com.br/player_video_v3.swf?mediaId=15951931").as_deref(), Some("15951931"));
        assert_eq!(
            id("http://tvuol.uol.com.br/video/incendio-destroi-uma-das-maiores-casas-noturnas-de-londres-04024E9A3268D4C95326").as_deref(),
            Some("incendio-destroi-uma-das-maiores-casas-noturnas-de-londres-04024E9A3268D4C95326")
        );
        assert_eq!(id("http://mais.uol.com.br/static/uolplayer/index.html?mediaId=15951931").as_deref(), Some("15951931"));
        assert_eq!(id("http://mais.uol.com.br/view/15954259").as_deref(), Some("15954259"));
        assert_eq!(id("http://noticias.band.uol.com.br/brasilurgente/video/2016/08/05/15951931/miss-simpatia-e-encontrada-morta.html").as_deref(), Some("15951931"));
        assert_eq!(id("http://videos.band.uol.com.br/programa.asp?e=noticias&pr=brasil-urgente&v=15951931&t=Policia").as_deref(), Some("15951931"));
        assert!(id("http://mais.uol.com.br/view/cphaa0gl2x8r/incendio-destroi-uma-das-maiores-casas-noturnas-de-londres-04024E9A3268D4C95326").is_some());
        assert!(id("http://noticias.uol.com.br//videos/assistir.htm?video=rafaela-silva-inspira-criancas-no-judo-04024D983968D4C95326").is_some());
        assert_eq!(id("http://mais.uol.com.br/view/e0qbgxid79uv/15275470").as_deref(), Some("15275470"));
        assert!(id("https://www.uol.com.br/").is_none());
        let list = serde_json::json!({"HLS": {"url": "https://h/a.m3u8", "token": "t1"}, "720p": {"secureUrl": "https://h/a_720.mp4", "sign": "s"}, "x": 1});
        let f = formats_from(&list, 3);
        let hls = f.iter().find(|f| f.format_id == "hls").unwrap();
        assert_eq!(hls.url, "https://h/a.m3u8?ver=3&r=http%3A%2F%2Fmais.uol.com.br&token=t1");
        assert_eq!(hls.segment_query.as_deref(), Some("ver=3&r=http%3A%2F%2Fmais.uol.com.br&token=t1"));
        let p = f.iter().find(|f| f.format_id == "720p").unwrap();
        assert_eq!((p.height, p.preference), (Some(720), Some(3)));
        let item = serde_json::json!({"mediaId": 15951931, "title": "Miss", "publishDate": "2016-08-05 15:31:00 -0300", "duration": "00:01:50"});
        let m = media_from(&item, f, "u");
        assert_eq!((m.id.as_str(), m.timestamp, m.duration), ("15951931", Some(1470421860), Some(110.0)));
    }
}
