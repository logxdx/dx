//! Yahoo (news, finance, entertainment, sports... `*.yahoo.com/.../<slug>-<number>.html`): the page's JSON-LD names
//! the video's id, and Yahoo's video API (`video-api.yql.yahoo.com/v1/video/sapi/streams/<uuid>`) gives the MP4
//! file, the HLS ladder and captions. A page whose video Yahoo only embeds (YouTube) goes to that site.
//!
//! Yahoo! Japan News (`news.yahoo.co.jp/articles/<id>`, `/feature/<n>`): the page's preloaded state names the
//! video's content id, and Yahoo Japan's video API (signed with an MD5 of the page's space id) gives the HLS ladder
//! and MP4 files. Japan only.

use crate::extract::util::{date_from_unix, host, jnum, json_ld, jstr, path_parts, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle, Thumbnail};
use serde_json::Value;
use std::collections::BTreeMap;

pub fn matches(url: &str) -> bool {
    let h = host(url);
    if h == "news.yahoo.co.jp" {
        return japan_id(url).is_some();
    }
    if !(h == "yahoo.com" || h.ends_with(".yahoo.com")) {
        return false;
    }
    let Some(last) = path_parts(url).last().cloned() else { return false };
    let Some(stem) = last.strip_suffix(".html") else { return false };
    // `<slug>-<digits>` or `<slug>-<digits>-<partner>`.
    let parts: Vec<&str> = stem.rsplitn(3, '-').collect();
    let digits = |s: &str| s.len() >= 6 && s.chars().all(|c| c.is_ascii_digit());
    parts.first().is_some_and(|p| digits(p)) || (parts.len() >= 2 && parts[0].chars().all(|c| c.is_ascii_lowercase()) && digits(parts[1]))
}

/// The article id of a Yahoo! Japan News link (`/articles/<id>`, `/feature/<id>`).
fn japan_id(url: &str) -> Option<String> {
    let p = path_parts(url);
    (p.len() >= 2 && matches!(p[0].as_str(), "articles" | "feature") && !p[1].is_empty() && p[1].chars().all(|c| c.is_ascii_alphanumeric()))
        .then(|| p[1].clone())
}

/// The `ak` parameter of Yahoo Japan's video API: MD5 of `<spaceId>_news.yahoo.co.jp` (empty without a space id).
fn japan_ak(space_id: Option<&str>) -> String {
    use md5::{Digest, Md5};
    match space_id.filter(|s| !s.is_empty()) {
        Some(s) => Md5::digest(format!("{s}_news.yahoo.co.jp").as_bytes()).iter().map(|b| format!("{b:02x}")).collect(),
        None => String::new(),
    }
}

/// The formats of a Yahoo Japan video API answer (`ResultSet.Result[].VideoUrlSet.VideoUrl[]`).
fn japan_formats(api: &Value) -> Vec<Format> {
    let mut out: Vec<Format> = Vec::new();
    for r in api.pointer("/ResultSet/Result").and_then(Value::as_array).into_iter().flatten() {
        for v in r.pointer("/VideoUrlSet/VideoUrl").and_then(Value::as_array).into_iter().flatten() {
            let (Some(delivery), Some(u)) = (jstr(v, &["delivery"]), jstr(v, &["Url"]).filter(|u| u.starts_with("http"))) else { continue };
            if out.iter().any(|f| f.url == u) {
                continue;
            }
            if delivery == "hls" {
                out.push(Format::hls("hls", &u));
                continue;
            }
            let tbr = jnum(v, &["bitrate"]).filter(|b| *b > 0.0);
            let mut f = Format::http(&tbr.map(|t| format!("http-{}", t as u64)).unwrap_or_else(|| "http".into()), &u, "mp4");
            f.tbr = tbr;
            f.width = jnum(v, &["width"]).map(|x| x as u32).filter(|x| *x > 0);
            f.height = jnum(v, &["height"]).map(|x| x as u32).filter(|x| *x > 0);
            out.push(f);
        }
    }
    out
}

async fn extract_japan(http: &Http, url: &str) -> Result<Extracted> {
    use crate::extract::util::{json_after, meta};
    let id = japan_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page_url, html) = http.get_text(url, &[]).await?;
    let state = json_after(&html, "__PRELOADED_STATE__").unwrap_or(Value::Null);
    let content_id = state["articleDetail"]["paragraphs"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|p| p["objectItems"].as_array().into_iter().flatten())
        .find_map(|o| o["video"]["vid"].as_u64())
        .ok_or_else(|| ExtractError::unavailable("Yahoo! Japan News: this article does not contain a video"))?;
    let ak = japan_ak(jstr(&state, &["pageData", "spaceId"]).as_deref());
    let api = format!(
        "https://feapi-yvpub.yahooapis.jp/v1/content/{content_id}?appid=dj0zaiZpPVZMTVFJR0FwZWpiMyZzPWNvbnN1bWVyc2VjcmV0Jng9YjU-&output=json&domain=news.yahoo.co.jp&ak={ak}&device_type=1100"
    );
    let data = http.get_json(&api, &[]).await?;
    let formats = japan_formats(&data);
    if formats.is_empty() {
        let domestic = data.pointer("/ResultSet/Result/0/Check/Domestic").and_then(Value::as_i64) == Some(1);
        return Err(if domestic {
            ExtractError::new("GEO_BLOCKED", "Yahoo! Japan News: this video is only available in Japan")
        } else {
            ExtractError::unavailable("Yahoo! Japan News: no stream for this video")
        });
    }
    let r0 = data.pointer("/ResultSet/Result/0").cloned().unwrap_or(Value::Null);
    let thumb = jstr(&state, &["pageData", "ogpImage"]).or_else(|| meta(&html, &["og:image", "twitter:image"]));
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(&state, &["articleDetail", "headline"])
            .or_else(|| jstr(&state, &["pageData", "pageParam", "title"]))
            .or_else(|| meta(&html, &["og:title", "twitter:title"]))
            .or_else(|| jstr(&r0, &["Title"]))
            .unwrap_or(id),
        extractor: "yahoo:japannews".into(),
        webpage_url: page_url,
        description: jstr(&state, &["pageData", "description"]).or_else(|| meta(&html, &["og:description", "description"])),
        duration: jnum(&r0, &["Duration"]).filter(|d| *d > 0.0),
        channel: jstr(&r0, &["Copyright"]),
        thumbnails: thumb.clone().map(|url| vec![Thumbnail { url, width: None, height: None }]).unwrap_or_default(),
        thumbnail: thumb,
        formats,
        ..Default::default()
    }))
}

fn is_uuid(s: &str) -> bool {
    s.len() == 36 && s.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
}

/// The region Yahoo's API wants: the page's country subdomain (`uk.news.yahoo.com`), else US.
fn region(url: &str) -> String {
    let h = host(url);
    let first = h.split('.').next().unwrap_or("");
    let first = first.split('-').next().unwrap_or(first);
    match first {
        "malaysia" => "MY".into(),
        c if c.len() == 2 => c.to_ascii_uppercase(),
        _ => "US".into(),
    }
}

/// The page's video: its id and the JSON-LD `VideoObject` (the page's own, or an article's `video`).
fn page_video(html: &str) -> Option<(String, Value)> {
    for item in json_ld(html) {
        let cands = [Some(&item), item.get("video")];
        for v in cands.into_iter().flatten() {
            if jstr(v, &["@type"]).as_deref() != Some("VideoObject") {
                continue;
            }
            let id = jstr(v, &["identifier"])
                .filter(|i| is_uuid(i))
                .or_else(|| jstr(v, &["contentUrl"]).and_then(|u| u.split('/').next_back()?.split(['.', '?']).next().map(str::to_string)).filter(|i| is_uuid(i)));
            if let Some(id) = id {
                return Some((id, v.clone()));
            }
        }
    }
    None
}

fn add_streams(obj: &Value, kind: &str, formats: &mut Vec<Format>, subs: &mut BTreeMap<String, Vec<Subtitle>>) {
    for s in obj["streams"].as_array().into_iter().flatten() {
        let (Some(h), Some(p)) = (jstr(s, &["host"]), jstr(s, &["path"])) else { continue };
        let u = format!("{h}{p}");
        if !u.starts_with("http") || formats.iter().any(|f| f.url == u) {
            continue;
        }
        if jstr(s, &["format"]).as_deref() == Some("m3u8") || kind == "m3u8" {
            formats.push(Format::hls("hls", &u));
            continue;
        }
        let tbr = jnum(s, &["bitrate"]).filter(|b| *b > 0.0);
        let mut f = Format::http(&tbr.map(|t| format!("{kind}-{}", t as u64)).unwrap_or_else(|| kind.to_string()), &u, "mp4");
        f.tbr = tbr;
        f.width = jnum(s, &["width"]).map(|x| x as u32).filter(|x| *x > 0);
        f.height = jnum(s, &["height"]).map(|x| x as u32).filter(|x| *x > 0);
        f.fps = jnum(s, &["framerate"]).filter(|x| *x > 0.0);
        formats.push(f);
    }
    for c in obj["closedcaptions"].as_array().into_iter().flatten() {
        let Some(u) = jstr(c, &["url"]).filter(|u| u.starts_with("https://") && !u.starts_with("https://null/")) else { continue };
        let ext = match jstr(c, &["content_type"]).unwrap_or_default().as_str() {
            "text/vtt" => "vtt",
            "text/srt" => "srt",
            t if t.contains("ttml") => "ttml",
            _ => continue,
        };
        let lang = jstr(c, &["lang"]).unwrap_or_else(|| "en-US".into());
        let list = subs.entry(lang).or_default();
        if !list.iter().any(|s| s.url == u) {
            list.push(Subtitle { url: u, ext: ext.into(), name: None });
        }
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if host(url) == "news.yahoo.co.jp" {
        return extract_japan(http, url).await;
    }
    let (page_url, html) = http.get_text(url, &[]).await?;
    let Some((id, ld)) = page_video(&html) else {
        // An article: its player may be YouTube's or another site's.
        return super::generic::extract(http, &page_url).await;
    };
    let region = region(&page_url);
    let mut formats = Vec::new();
    let mut subtitles = BTreeMap::new();
    let mut meta = Value::Null;
    let mut status = None;
    // A recorded video is its MP4 file (as yt-dlp takes it; the HLS ladder keeps the sound in a separate rendition);
    // a live stream is HLS. The HLS ladder is asked for only when no MP4 came.
    for kind in ["mp4", "m3u8"] {
        if kind == "m3u8" && !formats.is_empty() && meta.get("uplynk_live").and_then(Value::as_bool) != Some(true) {
            break;
        }
        let api = format!("https://video-api.yql.yahoo.com/v1/video/sapi/streams/{id}?format={kind}&region={region}");
        let Ok(v) = http.get_json(&api, &[]).await else { continue };
        let Some(obj) = v.pointer("/query/results/mediaObj/0") else { continue };
        if meta.is_null() {
            meta = obj["meta"].clone();
        }
        status = status.or_else(|| jstr(obj, &["status", "msg"]));
        add_streams(obj, kind, &mut formats, &mut subtitles);
    }
    if formats.is_empty() {
        return Err(match status.as_deref() {
            Some("geo restricted") => ExtractError::new("GEO_BLOCKED", "Yahoo: this video isn't available in your country"),
            Some(s) => ExtractError::unavailable(format!("Yahoo: {s}")),
            None => ExtractError::unavailable("Yahoo: no stream for this video"),
        });
    }
    let ts = jstr(&meta, &["publish_time"]).or_else(|| jstr(&ld, &["uploadDate"])).and_then(|t| unix_from_iso(&t));
    let thumb = jstr(&meta, &["thumbnail"]).map(|t| t.replacen("http://", "https://", 1));
    let live = meta.get("uplynk_live").and_then(Value::as_bool) == Some(true);
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(&meta, &["title"]).or_else(|| jstr(&ld, &["name"])).unwrap_or(id),
        extractor: "yahoo".into(),
        webpage_url: page_url,
        description: jstr(&meta, &["description"]).or_else(|| jstr(&ld, &["description"])),
        duration: jnum(&meta, &["duration"]).filter(|d| *d > 0.0),
        view_count: jnum(&meta, &["view_count"]).map(|v| v as u64),
        channel: jstr(&meta, &["show_name"]).or_else(|| jstr(&meta, &["provider_name"])),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        is_live: live.then_some(true),
        thumbnails: thumb.clone().map(|url| vec![Thumbnail { url, width: None, height: None }]).unwrap_or_default(),
        thumbnail: thumb,
        formats,
        subtitles,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_ids_and_streams() {
        assert!(matches("https://www.yahoo.com/entertainment/videos/michael-bolton-shares-rare-photo-235854590.html"));
        assert!(matches("https://www.yahoo.com/entertainment/v/longtime-cbs-news-60-minutes-032036500-cbs.html"));
        assert!(matches("https://malaysia.news.yahoo.com/video/bystanders-help-ontario-policeman-bust-190932818.html"));
        assert!(!matches("https://www.yahoo.com/news/videos/"));
        assert_eq!(region("https://uk.news.yahoo.com/x-1.html"), "UK");
        assert_eq!(region("https://es-us.noticias.yahoo.com/x-1.html"), "ES");
        assert_eq!(region("https://www.yahoo.com/x-1.html"), "US");
        let html = r#"<script type="application/ld+json">{"@type":"VideoObject","identifier":"124c3ee4-53cc-33ea-b246-52593759d706","name":"M"}</script>"#;
        assert_eq!(page_video(html).unwrap().0, "124c3ee4-53cc-33ea-b246-52593759d706");
        let obj = serde_json::json!({"streams": [{"host": "https://edge.example/", "path": "high.mp4", "bitrate": 0}],
            "closedcaptions": [{"lang": "en-US", "url": "https://s.yimg.com/a.vtt", "content_type": "text/vtt"},
                               {"lang": "en-US", "url": "https://null/a.m3u8", "content_type": "application/vnd.apple.mpegurl"}]});
        let (mut f, mut s) = (Vec::new(), BTreeMap::new());
        add_streams(&obj, "mp4", &mut f, &mut s);
        assert_eq!(f[0].format_id, "mp4");
        assert_eq!(s["en-US"].len(), 1);
    }

    #[test]
    fn japan_news() {
        assert!(matches("https://news.yahoo.co.jp/articles/a70fe3a064f1cfec937e2252c7fc6c1ba3201c0e"));
        assert!(matches("https://news.yahoo.co.jp/feature/1356"));
        assert!(!matches("https://news.yahoo.co.jp/"));
        assert_eq!(japan_ak(Some("2079510507")), "fa9b44b2f2153735d62047625cdb12b8");
        assert_eq!(japan_ak(None), "");
        let api = serde_json::json!({"ResultSet": {"Result": [{"VideoUrlSet": {"VideoUrl": [
            {"delivery": "hls", "Url": "https://v.yimg.jp/a.m3u8"},
            {"delivery": "progressive", "Url": "https://v.yimg.jp/a.mp4", "bitrate": 1200, "width": 1280, "height": 720},
            {"delivery": "hls", "Url": "https://v.yimg.jp/a.m3u8"}]}}]}});
        let f = japan_formats(&api);
        assert_eq!(f.iter().map(|f| f.format_id.as_str()).collect::<Vec<_>>(), vec!["hls", "http-1200"]);
        assert_eq!(f[1].height, Some(720));
    }
}
