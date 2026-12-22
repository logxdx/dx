//! Yahoo (news, finance, entertainment, sports... `*.yahoo.com/.../<slug>-<number>.html`): the page's JSON-LD names
//! the video's id, and Yahoo's video API (`video-api.yql.yahoo.com/v1/video/sapi/streams/<uuid>`) gives the MP4
//! file, the HLS ladder and captions. A page whose video Yahoo only embeds (YouTube) goes to that site.

use crate::extract::util::{date_from_unix, host, jnum, json_ld, jstr, path_parts, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle, Thumbnail};
use serde_json::Value;
use std::collections::BTreeMap;

pub fn matches(url: &str) -> bool {
    let h = host(url);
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
}
