//! Dzen (formerly Yandex Zen) videos (`dzen.ru/video/watch/<id>`, `dzen.ru/shorts/<id>`, `dzen.ru/media/.../<slug>-<id>`):
//! the page's server-side data (`ssrData.videoMetaResponse`) lists HLS, DASH and MP4 streams.

use crate::extract::util::{date_from_unix, host, jnum, jstr, json_after_re, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

pub fn matches(url: &str) -> bool {
    page_kind(url).is_some()
}

fn page_kind(url: &str) -> Option<String> {
    if !matches!(host(url).as_str(), "dzen.ru" | "zen.yandex.ru") {
        return None;
    }
    let p = path_parts(url);
    let parts: Vec<&str> = p.iter().map(String::as_str).collect();
    let id = match parts.as_slice() {
        ["video", "watch", id] | ["watch", id] | ["shorts", id] => id.to_string(),
        // `/media/<channel>/<slug>-<id>` and `/media/id/<channel id>/<slug>-<id>`
        ["media", .., last] if parts.len() >= 3 => last.rsplit('-').next()?.to_string(),
        _ => return None,
    };
    (id.len() >= 16 && id.chars().all(|c| c.is_ascii_alphanumeric())).then_some(id)
}

/// The value of the `ct` (content type) query parameter of a stream link.
fn ct(u: &str) -> Option<String> {
    crate::extract::util::query_param(u, "ct")
}

/// Every stream link in the video data, without the `dzen_dash` marker some carry, without repeats.
fn stream_urls(video: &Value) -> Vec<String> {
    let mut raw: Vec<String> = Vec::new();
    raw.extend(jstr(video, &["id"]));
    raw.extend(video["streams"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(str::to_string)));
    for key in ["mp4Streams", "oneVideoStreams"] {
        raw.extend(video[key].as_array().into_iter().flatten().filter_map(|v| jstr(v, &["url"])));
    }
    let mut out: Vec<String> = Vec::new();
    for u in raw.into_iter().filter(|u| u.starts_with("http")) {
        let clean = match url::Url::parse(&u) {
            Ok(mut p) => {
                let q: Vec<(String, String)> = p.query_pairs().filter(|(k, _)| k != "dzen_dash").map(|(k, v)| (k.into_owned(), v.into_owned())).collect();
                p.query_pairs_mut().clear().extend_pairs(q);
                p.to_string()
            }
            Err(_) => u,
        };
        if !out.contains(&clean) {
            out.push(clean);
        }
    }
    out
}

fn formats_from(video: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    for u in stream_urls(video) {
        let ct = ct(&u);
        let ext = crate::extract::util::url_ext(&u);
        if ext.as_deref() == Some("mpd") || ct.as_deref() == Some("6") {
            out.push(Format::dash("dash", &u));
        } else if ext.as_deref() == Some("m3u8") || ct.as_deref() == Some("8") {
            out.push(Format::hls("hls", &u));
        } else if ct.as_deref() == Some("0") {
            let ty = crate::extract::util::query_param(&u, "type").unwrap_or_default();
            let mut f = Format::http(&format!("mp4-{ty}"), &u, "mp4");
            // The CDN's (OK.ru's) quality numbers.
            f.height = match ty.as_str() {
                "4" => Some(144),
                "0" => Some(240),
                "1" => Some(360),
                "2" => Some(480),
                "3" => Some(720),
                "5" => Some(1080),
                "6" => Some(1440),
                "7" => Some(2160),
                _ => None,
            };
            out.push(f);
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = page_kind(url).ok_or_else(|| ExtractError::unsupported(url))?;
    // Dzen first sends a visitor through Yandex's single-sign-on check; the cookie it sets after that check lets the
    // page through directly.
    let cookie = match http.cookie_header("https://dzen.ru/") {
        Some(c) => format!("{c}; zen_sso_checked=1"),
        None => "zen_sso_checked=1".to_string(),
    };
    let headers = [("Cookie", cookie.as_str())];
    let (mut page_url, mut html) = http.get_text(url, &headers).await?;
    if host(&page_url).ends_with("passport.yandex.ru") {
        static IT: OnceLock<Regex> = OnceLock::new();
        let re = IT.get_or_init(|| Regex::new(r"(?:var|let|const)\s+it\s*=").unwrap());
        let ret = json_after_re(&html, re).and_then(|v| jstr(&v, &["retpath"])).ok_or_else(|| ExtractError::parse("Dzen: sign-on page without a way back"))?;
        (page_url, html) = http.get_text(&ret, &headers).await?;
    }
    static PARAMS: OnceLock<Regex> = OnceLock::new();
    let re = PARAMS.get_or_init(|| Regex::new(r#"_params\s*=\s*\(\s*\{"ssrData""#).unwrap());
    let start = re.find(&html).ok_or_else(|| ExtractError::parse("Dzen: no video data in the page"))?.start();
    let params = crate::extract::util::json_at(&html, html[start..].find('{').map(|i| start + i).unwrap_or(start))
        .ok_or_else(|| ExtractError::parse("Dzen: unreadable video data"))?;
    let vm = &params["ssrData"]["videoMetaResponse"];
    if !vm.is_object() {
        return Err(ExtractError::unavailable("Dzen: video not found"));
    }
    let video = &vm["video"];
    let formats = formats_from(video);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Dzen returned no streams"));
    }
    let ts = jnum(vm, &["publicationDate"]).map(|t| t as i64).filter(|t| *t > 0);
    Ok(Extracted::Video(Media {
        id: jstr(vm, &["publicationObjectId"]).unwrap_or(id.clone()),
        title: jstr(vm, &["title"]).unwrap_or_else(|| id.clone()),
        extractor: "dzen.ru".into(),
        webpage_url: jstr(vm, &["link"]).unwrap_or(page_url),
        description: jstr(vm, &["description"]),
        uploader: jstr(vm, &["source", "title"]),
        uploader_id: jstr(vm, &["source", "id"]),
        duration: jnum(video, &["duration"]),
        view_count: jnum(video, &["views"]).map(|x| x as u64),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnail: jstr(vm, &["image"]),
        tags: vm["tags"].as_array().into_iter().flatten().filter_map(|t| t.as_str().map(str::to_string)).collect(),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_streams() {
        assert_eq!(page_kind("https://dzen.ru/video/watch/6002240ff8b1af50bb2da5e3").as_deref(), Some("6002240ff8b1af50bb2da5e3"));
        assert_eq!(page_kind("https://zen.yandex.ru/video/watch/6002240ff8b1af50bb2da5e3").as_deref(), Some("6002240ff8b1af50bb2da5e3"));
        assert_eq!(
            page_kind("https://dzen.ru/media/id/606fd806cc13cb3c58c05cf5/novyi-samsung-fold-3-moskvich-barahlit-612f93b7f8d48e7e945792a2?from=channel").as_deref(),
            Some("612f93b7f8d48e7e945792a2")
        );
        assert_eq!(page_kind("https://dzen.ru/techinsider"), None);
        let v = serde_json::json!({
            "id": "https://vd2.okcdn.ru/video.m3u8?ct=8&id=1",
            "streams": ["https://vd2.okcdn.ru/video.m3u8?ct=8&id=1", "https://vd2.okcdn.ru/?ct=6&id=1&dzen_dash=.mp4", "https://vd2.okcdn.ru/?ct=0&type=3&id=1"],
            "oneVideoStreams": [{"url": "https://vd2.okcdn.ru/?ct=6&id=1", "type": "dash"}]
        });
        let f = formats_from(&v);
        assert_eq!(f.iter().map(|f| f.format_id.as_str()).collect::<Vec<_>>(), vec!["hls", "dash", "mp4-3"]);
    }
}
