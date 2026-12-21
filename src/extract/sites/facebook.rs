//! Facebook public videos and reels (`facebook.com/<page>/videos/<id>`, `/watch/?v=<id>`, `/reel/<id>`,
//! `/video.php?v=<id>`, `/share/v/...`, `fb.watch/...`), read from the page as a logged-out browser sees it: the
//! progressive SD and HD files the web player uses, or the embed player's. Videos Facebook shows only to signed-in
//! viewers answer LOGIN_REQUIRED (pass `--cookies`).

use crate::extract::util::{date_from_unix, enc, host, html_title, json_at, jstr, meta, path_parts, query_param, title_from_text};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use regex::Regex;
use std::sync::OnceLock;

const ACCEPT: (&str, &str) = ("Accept", "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8");

pub fn matches(url: &str) -> bool {
    let h = host(url);
    if h == "fb.watch" {
        return path_parts(url).len() == 1;
    }
    if !(h == "facebook.com" || h == "web.facebook.com" || h == "mbasic.facebook.com") {
        return false;
    }
    let p = path_parts(url);
    matches!(p.first().map(String::as_str), Some("share")) && matches!(p.get(1).map(String::as_str), Some("v" | "r")) || video_id(url).is_some()
}

/// The numeric video id a link names, if it names one directly.
fn video_id(url: &str) -> Option<String> {
    let num = |s: &str| (s.len() >= 6 && s.chars().all(|c| c.is_ascii_digit())).then(|| s.to_string());
    let p = path_parts(url);
    if let Some(v) = query_param(url, "v").filter(|_| p.first().is_some_and(|s| s == "watch" || s == "video.php")) {
        return num(&v);
    }
    if let Some(i) = p.iter().position(|s| s == "videos" || s == "reel" || s == "reels") {
        // `/<page>/videos/<slug>/<id>/` or `/<page>/videos/<id>/`.
        return p[i + 1..].iter().rev().find_map(|s| num(s));
    }
    None
}

fn json_string(raw: &str) -> Option<String> {
    serde_json::from_str::<String>(&format!("\"{raw}\"")).ok().filter(|s| s.starts_with("http"))
}

/// (SD, HD) links of video `id` (or the first video) in the page's Relay data.
fn native_urls(html: &str, id: Option<&str>) -> (Option<String>, Option<String>) {
    let marker = "\"videoDeliveryLegacyFields\":";
    let mut first = None;
    let mut from = 0;
    while let Some(i) = html[from..].find(marker) {
        let at = from + i + marker.len();
        from = at;
        let Some(v) = json_at(html, at) else { continue };
        let pair = (jstr(&v, &["browser_native_sd_url"]), jstr(&v, &["browser_native_hd_url"]));
        if pair.0.is_none() && pair.1.is_none() {
            continue;
        }
        if id.is_none() || jstr(&v, &["id"]).as_deref() == id {
            return pair;
        }
        first.get_or_insert(pair);
    }
    if let Some(p) = first {
        return p;
    }
    // The embed player's page.
    static SD: OnceLock<Regex> = OnceLock::new();
    static HD: OnceLock<Regex> = OnceLock::new();
    let sd = SD.get_or_init(|| Regex::new(r#""sd_src(?:_no_ratelimit)?":"([^"]+)""#).unwrap());
    let hd = HD.get_or_init(|| Regex::new(r#""hd_src(?:_no_ratelimit)?":"([^"]+)""#).unwrap());
    (sd.captures(html).and_then(|c| json_string(&c[1])), hd.captures(html).and_then(|c| json_string(&c[1])))
}

fn number_after(html: &str, key: &str) -> Option<f64> {
    let i = html.find(key)? + key.len();
    let rest = &html[i..];
    let end = rest.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(rest.len());
    rest[..end].parse().ok()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let mut page = url.replacen("://m.facebook.com", "://www.facebook.com", 1).replacen("://web.facebook.com", "://www.facebook.com", 1);
    if host(&page) == "facebook.com" && !page.contains("://www.") {
        page = page.replacen("://facebook.com", "://www.facebook.com", 1);
    }
    let (final_url, html) = http.get_text(&page, &[ACCEPT, ("Sec-Fetch-Mode", "navigate")]).await?;
    if final_url.contains("/login") || final_url.contains("/checkpoint/") {
        return Err(ExtractError::login("Facebook shows this video only to signed-in viewers (pass --cookies)"));
    }
    let og_url = meta(&html, &["og:url"]).unwrap_or_default();
    let id = video_id(&final_url).or_else(|| video_id(&og_url)).or_else(|| video_id(url));
    let (mut sd, mut hd) = native_urls(&html, id.as_deref());
    if sd.is_none() && hd.is_none() {
        let plugin = format!("https://www.facebook.com/plugins/video.php?href={}", enc(&final_url));
        if let Ok((_, embed)) = http.get_text(&plugin, &[ACCEPT]).await {
            (sd, hd) = native_urls(&embed, id.as_deref());
        }
    }
    if sd.is_none() && hd.is_none() {
        if html.contains("login_form") || html.contains("/login/?next") && id.is_none() {
            return Err(ExtractError::login("Facebook shows this video only to signed-in viewers (pass --cookies)"));
        }
        return Err(ExtractError::unavailable("Facebook: no video found (private, removed, or only for signed-in viewers: try --cookies)"));
    }
    let mut formats = Vec::new();
    if let Some(u) = sd {
        let mut f = Format::http("sd", &u, "mp4");
        f.preference = Some(-1);
        formats.push(f);
    }
    if let Some(u) = hd {
        formats.push(Format::http("hd", &u, "mp4"));
    }
    let id = id.unwrap_or_else(|| "video".into());
    let desc = meta(&html, &["og:description", "description"]);
    // og:title reads "2.8M views · 1.3K reactions | <title> | Facebook".
    let og_title = meta(&html, &["og:title"]).or_else(|| html_title(&html)).map(|t| {
        let parts: Vec<&str> = t.split(" | ").collect();
        let parts: Vec<&str> = parts.into_iter().filter(|p| *p != "Facebook" && !p.contains(" views")).collect();
        parts.join(" | ")
    });
    let title = desc
        .as_deref()
        .and_then(|d| title_from_text(d, 100))
        .or(og_title.filter(|t| !t.is_empty()))
        .unwrap_or_else(|| format!("Facebook video {id}"));
    static OWNER: OnceLock<Regex> = OnceLock::new();
    let owner = OWNER
        .get_or_init(|| Regex::new(r#""owner":\{"__typename":"(?:User|Page)","name":"([^"]+)""#).unwrap())
        .captures(&html)
        .and_then(|c| serde_json::from_str::<String>(&format!("\"{}\"", &c[1])).ok());
    let ts = number_after(&html, "\"publish_time\":").map(|t| t as i64);
    let duration = number_after(&html, "\"length_in_second\":").or_else(|| {
        static D: OnceLock<Regex> = OnceLock::new();
        D.get_or_init(|| Regex::new(r#""playable_duration_in_ms":(\d+)"#).unwrap()).captures(&html).and_then(|c| c[1].parse::<f64>().ok()).map(|ms| ms / 1000.0)
    });
    let thumb = meta(&html, &["og:image"]);
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title,
        extractor: "facebook".into(),
        webpage_url: if og_url.starts_with("http") { og_url } else { final_url },
        description: desc,
        uploader: owner,
        duration,
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnail: thumb,
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_page_data() {
        assert_eq!(video_id("https://www.facebook.com/facebook/videos/10153231379946729/").as_deref(), Some("10153231379946729"));
        assert_eq!(video_id("https://www.facebook.com/watch/?v=10153231379946729").as_deref(), Some("10153231379946729"));
        assert_eq!(video_id("https://www.facebook.com/reel/1195289147628387").as_deref(), Some("1195289147628387"));
        assert_eq!(video_id("https://www.facebook.com/page/videos/some-slug/123456789012/").as_deref(), Some("123456789012"));
        assert!(matches("https://www.facebook.com/share/v/1AbCdEf/"));
        assert!(matches("https://fb.watch/abcD12/"));
        assert!(!matches("https://www.facebook.com/facebook"));
        let html = r#"x"videoDeliveryLegacyFields":{"browser_native_sd_url":"https:\/\/v\/other_sd.mp4","browser_native_hd_url":null,"id":"1"}y
            "videoDeliveryLegacyFields":{"dash_manifest_url":null,"browser_native_sd_url":"https:\/\/v\/sd.mp4?a=1&b=2","browser_native_hd_url":"https:\/\/v\/hd.mp4","id":"42"}"#;
        assert_eq!(native_urls(html, Some("42")), (Some("https://v/sd.mp4?a=1&b=2".into()), Some("https://v/hd.mp4".into())));
        assert_eq!(native_urls(html, Some("7")).0.as_deref(), Some("https://v/other_sd.mp4"));
        assert_eq!(native_urls(r#"{"hd_src":"https:\/\/v\/h.mp4","sd_src":"https:\/\/v\/s.mp4"}"#, None).1.as_deref(), Some("https://v/h.mp4"));
    }
}
