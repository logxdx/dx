//! CNN videos (`cnn.com/<yyyy>/<mm>/<dd>/<section>/video/<slug>`, `edition.cnn.com/...`, `cnn.com/videos/...`, and
//! articles with players): each `video-player` element on the page names a media id; CNN's video API gives the MP4
//! file and WebVTT captions, and the ngtv media API (with the app id the page carries) the HLS ladder. A page with
//! several players is a playlist.

use crate::extract::util::{date_from_unix, host, html_unescape, jnum, jstr, json_after, parse_duration, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle, Thumbnail};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

pub fn matches(url: &str) -> bool {
    let h = host(url);
    let Ok(u) = url::Url::parse(url) else { return false };
    let path = u.path();
    if h == "cnnindonesia.com" {
        return indonesia_id(path).is_some();
    }
    matches!(h.as_str(), "cnn.com" | "edition.cnn.com" | "money.cnn.com" | "cnnespanol.cnn.com")
        && (path.contains("/video/") || path.starts_with("/videos/") || is_dated(path))
}

/// The video id of a CNN Indonesia link: `/<section>/<yyyymmdd>NNNNNN-NN-<id>/<slug>` or `/embed/video/<id>`.
fn indonesia_id(path: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^/(?:[\w-]+/\d{8}\d+-\d+-(\d+)/[\w-]+|embed/video/(\d+))/?$").unwrap());
    let c = re.captures(path)?;
    Some(c.get(1).or_else(|| c.get(2))?.as_str().to_string())
}

/// CNN Indonesia: the article's JSON-LD `VideoObject` (its `contentUrl` is the HLS master), else the player in the
/// embed page it names (`videoUrl : '...m3u8'`).
async fn extract_indonesia(http: &Http, url: &str) -> Result<Extracted> {
    use crate::extract::util::{json_ld, meta};
    let path = url::Url::parse(url).map(|u| u.path().to_string()).unwrap_or_default();
    let id = indonesia_id(&path).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page_url, html) = http.get_text(url, &[]).await?;
    let lds = json_ld(&html);
    let article = lds.iter().find(|v| jstr(v, &["@type"]).as_deref() == Some("NewsArticle")).cloned().unwrap_or(Value::Null);
    let video = lds
        .iter()
        .flat_map(|v| [Some(v), v.get("video")])
        .flatten()
        .find(|v| jstr(v, &["@type"]).as_deref() == Some("VideoObject"))
        .cloned()
        .unwrap_or(Value::Null);
    let mut stream = jstr(&video, &["contentUrl"]).filter(|u| u.contains(".m3u8"));
    if stream.is_none() {
        let embed_html = match jstr(&video, &["embedUrl"]) {
            Some(e) if e != page_url => http.get_text(&e, &[]).await.map(|r| r.1).unwrap_or_default(),
            _ => html.clone(),
        };
        stream = indonesia_player_url(&embed_html);
    }
    let stream = stream.ok_or_else(|| ExtractError::unavailable("CNN Indonesia: no video on this page"))?;
    let ts = jstr(&video, &["uploadDate"]).or_else(|| jstr(&article, &["datePublished"])).and_then(|d| unix_from_iso(&d));
    let thumb = jstr(&video, &["thumbnailUrl"]).or_else(|| meta(&html, &["og:image"]));
    let tags: Vec<String> = jstr(&video, &["keywords"])
        .or_else(|| meta(&html, &["keywords"]))
        .map(|k| k.split(',').map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).collect())
        .unwrap_or_default();
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(&video, &["name"]).or_else(|| meta(&html, &["og:title"])).map(|t| html_unescape(&t)).unwrap_or(id.clone()),
        extractor: "CNNIndonesia".into(),
        webpage_url: page_url,
        description: jstr(&video, &["description"]).or_else(|| meta(&html, &["og:description", "description"])).map(|t| html_unescape(&t)),
        duration: jstr(&video, &["duration"]).and_then(|d| parse_duration(&d)),
        uploader: jstr(&article, &["author", "name"]),
        timestamp: ts,
        // The link carries the date the story was filed, as yt-dlp reports it.
        upload_date: path.split('/').nth(2).and_then(|s| s.get(..8)).filter(|d| d.bytes().all(|b| b.is_ascii_digit())).map(str::to_string).or(ts.map(date_from_unix)),
        thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), width: None, height: None }).collect(),
        thumbnail: thumb,
        tags,
        formats: vec![Format::hls("hls", &stream)],
        ..Default::default()
    }))
}

/// The HLS link in a CNN Indonesia player page (`videoUrl : 'https://...m3u8'`).
fn indonesia_player_url(html: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"videoUrl\s*:\s*['"](https?://[^'"]+\.m3u8[^'"]*)['"]"#).unwrap());
    re.captures(html).map(|c| c[1].to_string())
}

/// An article path, `/2026/12/17/...` (articles often carry a player).
fn is_dated(path: &str) -> bool {
    let b = path.as_bytes();
    b.len() > 12 && b[0] == b'/' && b[5] == b'/' && b[8] == b'/' && b[11] == b'/' && path[1..5].bytes().chain(path[6..8].bytes()).chain(path[9..11].bytes()).all(|c| c.is_ascii_digit())
}

/// The `data-*` attributes of every `video-player` element that has a media id.
fn players(html: &str) -> Vec<BTreeMap<String, String>> {
    static TAG: OnceLock<Regex> = OnceLock::new();
    static ATTR: OnceLock<Regex> = OnceLock::new();
    let tag = TAG.get_or_init(|| Regex::new(r#"<div[^>]+data-component-name="video-player"[^>]*>"#).unwrap());
    let attr = ATTR.get_or_init(|| Regex::new(r#"(data-[a-z-]+)="([^"]*)""#).unwrap());
    let mut out: Vec<BTreeMap<String, String>> = Vec::new();
    for t in tag.find_iter(html) {
        let a: BTreeMap<String, String> = attr.captures_iter(t.as_str()).map(|c| (c[1].to_string(), html_unescape(&c[2]))).collect();
        if a.contains_key("data-media-id") && !out.iter().any(|o| o.get("data-media-id") == a.get("data-media-id")) {
            out.push(a);
        }
    }
    out
}

async fn media_for(http: &Http, p: &BTreeMap<String, String>, app_id: Option<&str>, page_url: &str) -> Media {
    let id = p["data-media-id"].clone();
    let mut formats = Vec::new();
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    let mut data = Value::Null;
    if let Some(parent) = p.get("data-video-resource-parent-uri") {
        let api = format!("https://fave.api.cnn.io/v1/video?id={id}&stellarUri={}", crate::extract::util::enc(parent));
        if let Ok(d) = http.get_json(&api, &[]).await {
            static RES: OnceLock<Regex> = OnceLock::new();
            let re = RES.get_or_init(|| Regex::new(r"-(\d+)x(\d+)_(\d+)k\.mp4").unwrap());
            for f in d["files"].as_array().into_iter().flatten() {
                let Some(u) = jstr(f, &["fileUri"]) else { continue };
                let mut fm = Format::http("direct", &u, "mp4");
                if let Some(c) = re.captures(&u) {
                    fm.width = c[1].parse().ok();
                    fm.height = c[2].parse().ok();
                    fm.tbr = c[3].parse().ok();
                }
                // One file with picture and sound, as yt-dlp prefers it.
                fm.preference = Some(1);
                formats.push(fm);
            }
            for t in d["closedCaptions"]["types"].as_array().into_iter().flatten() {
                let Some(u) = jstr(t, &["track", "url"]) else { continue };
                let ext = if u.ends_with(".vtt") { "vtt" } else if u.ends_with(".srt") { "srt" } else { "ttml" };
                subtitles.entry(jstr(t, &["track", "lang"]).unwrap_or_else(|| "en".into())).or_default().push(Subtitle {
                    url: u,
                    ext: ext.into(),
                    name: jstr(t, &["track", "label"]),
                });
            }
            data = d;
        }
    }
    if let Some(app) = app_id {
        if let Ok(m) = http.get_json(&format!("https://medium.ngtv.io/v2/media/{id}/desktop?appId={app}"), &[]).await {
            if let Some(u) = jstr(&m, &["media", "desktop", "unprotected", "unencrypted", "url"]) {
                formats.push(Format::hls("hls", &u));
            }
        }
    }
    let ts = jnum(&data, &["dateCreated", "uts"]).map(|ms| (ms / 1000.0) as i64).or_else(|| p.get("data-publish-date").and_then(|d| unix_from_iso(d)));
    let thumb = p
        .get("data-poster-image-override")
        .and_then(|j| serde_json::from_str::<Value>(j).ok())
        .and_then(|v| jstr(&v, &["big", "uri"]))
        .map(|u| format!("{}?c=original", u.split('?').next().unwrap_or(&u)));
    Media {
        id: id.clone(),
        title: jstr(&data, &["headline"]).or_else(|| p.get("data-headline").cloned()).unwrap_or(id.clone()),
        extractor: "cnn".into(),
        webpage_url: page_url.to_string(),
        description: jstr(&data, &["description"]).or_else(|| p.get("data-description").cloned()),
        duration: jnum(&data, &["trt"]).or_else(|| p.get("data-duration").and_then(|d| parse_duration(d))),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), width: None, height: None }).collect(),
        thumbnail: thumb,
        formats,
        subtitles,
        ..Default::default()
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if host(url) == "cnnindonesia.com" {
        return extract_indonesia(http, url).await;
    }
    let (page_url, html) = http.get_text(url, &[]).await?;
    let app_id = json_after(&html, "window.env").and_then(|e| jstr(&e, &["TOP_AUTH_SERVICE_APP_ID"]));
    let ps = players(&html);
    if ps.is_empty() {
        return Err(ExtractError::unavailable("CNN: no video player on this page"));
    }
    if ps.len() == 1 {
        let m = media_for(http, &ps[0], app_id.as_deref(), &page_url).await;
        if m.formats.is_empty() {
            return Err(ExtractError::unavailable("CNN: no streams for this video"));
        }
        return Ok(Extracted::Video(m));
    }
    // Several players: a playlist of this page's videos, each fetched in full here (they have no page of their own).
    let mut entries = Vec::new();
    for p in &ps {
        let slug = p.get("data-video-slug").cloned().unwrap_or_default();
        entries.push(crate::extract::Entry {
            url: format!("{}#cnn-media={}", page_url.split('#').next().unwrap_or(&page_url), p["data-media-id"]),
            id: Some(p["data-media-id"].clone()),
            title: p.get("data-headline").cloned().or(Some(slug)),
            duration: p.get("data-duration").and_then(|d| parse_duration(d)),
            uploader: None,
        });
    }
    if let Some(want) = url.split_once("#cnn-media=").map(|(_, m)| m.to_string()) {
        let p = ps.iter().find(|p| p["data-media-id"] == want).ok_or_else(|| ExtractError::unavailable("CNN: that video is no longer on the page"))?;
        return Ok(Extracted::Video(media_for(http, p, app_id.as_deref(), &page_url).await));
    }
    Ok(Extracted::Playlist(Playlist {
        id: page_url.trim_end_matches('/').rsplit('/').next().unwrap_or("cnn").to_string(),
        title: crate::extract::util::meta(&html, &["og:title"]).unwrap_or_else(|| "CNN".into()),
        extractor: "cnn".into(),
        webpage_url: page_url,
        uploader: Some("CNN".into()),
        entries,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_players() {
        assert!(matches("https://edition.cnn.com/2026/12/17/us/video/richard-glossip-oklahoma-death-row-probation-lead-jake-tapper"));
        assert!(matches("https://www.cnn.com/videos/world/2024/01/01/x.cnn"));
        assert!(matches("https://edition.cnn.com/2026/12/17/us/some-article"));
        assert!(!matches("https://edition.cnn.com/politics"));
        let h = r#"<div data-component-name="video-player" data-media-id="me1" data-headline="A &amp; B" data-duration="02:38"></div><div data-component-name="video-player" data-media-id="me1"></div>"#;
        let p = players(h);
        assert_eq!(p.len(), 1);
        assert_eq!(p[0]["data-headline"], "A & B");
    }

    #[test]
    fn indonesia() {
        assert!(matches("https://www.cnnindonesia.com/ekonomi/20220909212635-89-845885/alasan-harga-bbm-di-indonesia-masih-disubsidi"));
        assert!(matches("https://www.cnnindonesia.com/embed/video/845885"));
        assert!(!matches("https://www.cnnindonesia.com/ekonomi"));
        assert_eq!(indonesia_id("/internasional/20220911104341-139-846189/video-momen").as_deref(), Some("846189"));
        let h = "imageUrl : 'x',\n videoUrl    : 'https://vod.cnnindonesia.com/mc/a.smil/playlist.m3u8',";
        assert_eq!(indonesia_player_url(h).as_deref(), Some("https://vod.cnnindonesia.com/mc/a.smil/playlist.m3u8"));
    }
}
