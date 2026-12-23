//! TV 2 (Norway): video pages (`tv2.no/video/<section>/<slug>/<id>`, `.../<key>-<id>`, `tv2.no/v/<id>`) and
//! articles (`tv2.no/<section>/<slug>/<id>`) whose videos are listed as a playlist. News clips play through TV 2's
//! Vimond play API; older assets through the Sumo play API (yt-dlp's), which answers geo and sign-in refusals that
//! map to GEO_BLOCKED / LOGIN_REQUIRED.

use super::common::search;
use crate::extract::util::{host, html_unescape, jnum, jstr, meta, path_parts, unix_from_iso, url_ext, date_from_unix};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use regex::Regex;
use serde_json::{json, Value};

#[derive(Debug, PartialEq)]
enum Kind {
    Video(String),
    Article(String),
}

fn kind(url: &str) -> Option<Kind> {
    if host(url) != "tv2.no" {
        return None;
    }
    let p = path_parts(url);
    let last = p.last()?;
    let digits = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
    // The new video links end in `<10-char key>-<asset id>`.
    let id = if digits(last) {
        last.clone()
    } else {
        let (_, id) = last.rsplit_once('-')?;
        (digits(id) && p.first().is_some_and(|f| f == "video")).then(|| id.to_string())?
    };
    let first = p.first()?;
    let video_root = Regex::new(r"^v(?:ideo)?\d*$").unwrap();
    if video_root.is_match(first) {
        return (p.len() >= 2).then_some(Kind::Video(id));
    }
    (p.len() >= 2).then_some(Kind::Article(id))
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// Vimond's play answer (news clips): the recommended stream.
fn vimond_media(v: &Value, id: &str, url: &str) -> Option<Media> {
    let d = v["data"].as_array()?.first()?;
    let mut formats = Vec::new();
    let mut drm = false;
    for s in std::iter::once(&d["recommendedStream"]).chain(d["streams"].as_array().into_iter().flatten()) {
        let Some(u) = jstr(s, &["manifest", "uri"]).or_else(|| jstr(s, &["url"])) else { continue };
        if formats.iter().any(|f: &Format| f.url == u) {
            continue;
        }
        if d["isDrmProtected"].as_bool() == Some(true) {
            drm = true;
            continue;
        }
        let kind = jstr(s, &["mediaFormat"]).unwrap_or_default().to_ascii_lowercase();
        match (kind.as_str(), url_ext(&u).as_deref()) {
            ("hls", _) | (_, Some("m3u8")) => formats.push(Format::hls("hls", &u)),
            ("dash", _) | (_, Some("mpd")) => formats.push(Format::dash("dash", &u)),
            (_, Some("mp4")) => formats.push(Format::http("http", &u, "mp4")),
            _ => {}
        }
    }
    if formats.is_empty() && !drm {
        return None;
    }
    let ts = jstr(d, &["transmissionTime"]).and_then(|t| unix_from_iso(&t));
    Some(Media {
        id: jstr(d, &["assetId"]).unwrap_or_else(|| id.to_string()),
        title: jstr(d, &["assetTitle"]).unwrap_or_else(|| id.to_string()),
        extractor: "TV2".into(),
        webpage_url: url.to_string(),
        duration: jnum(d, &["duration"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        is_live: d["isLive"].as_bool(),
        formats,
        ..Default::default()
    })
}

/// The Sumo play API (yt-dlp's): HLS and DASH streams, or a refusal.
async fn sumo_formats(http: &Http, id: &str) -> Result<(Vec<Format>, bool)> {
    let mut formats: Vec<Format> = Vec::new();
    let mut drm = false;
    for protocol in ["HLS", "DASH"] {
        // The API explains a refusal (401) in its JSON body, so the status is read here rather than by `Http`.
        let u = format!("https://api.sumo.tv2.no/play/{id}?stream={protocol}");
        let r = http
            .client()
            .post(&u)
            .header("User-Agent", &http.user_agent)
            .header("content-type", "application/json")
            .body(json!({"device": {"id": "1-1-1", "name": "Nettleser (HTML)"}}).to_string())
            .send()
            .await
            .map_err(|e| ExtractError::new("NETWORK", format!("{u}: {e}")))?;
        let status = r.status().as_u16();
        let data: Value = r.text().await.ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
        if status == 401 || status == 403 {
            return Err(match jstr(&data, &["error", "code"]).as_deref() {
                Some("ASSET_PLAYBACK_INVALID_GEO_LOCATION") => ExtractError::new("GEO_BLOCKED", "TV 2: this video plays only in Norway (try --proxy)"),
                Some("SESSION_NOT_AUTHENTICATED") => ExtractError::login("TV 2: this video needs a TV 2 account (use --cookies)"),
                _ => ExtractError::new("HTTP_FORBIDDEN", jstr(&data, &["error", "description"]).unwrap_or_else(|| format!("{u} answered {status}"))),
            });
        }
        if status >= 400 {
            continue;
        }
        let pb = &data["playback"];
        drm |= pb["drmProtected"].as_bool() == Some(true);
        for s in pb["streams"].as_array().into_iter().flatten() {
            let Some(u) = jstr(s, &["url"]) else { continue };
            if formats.iter().any(|f| f.url == u) {
                continue;
            }
            let fid = format!("{}-{}", protocol.to_ascii_lowercase(), jstr(s, &["type"]).unwrap_or_default());
            match url_ext(&u).as_deref() {
                Some("m3u8") if !drm => formats.push(Format::hls(&fid, &u)),
                Some("mpd") if !drm => formats.push(Format::dash(&fid, &u)),
                Some("m3u8" | "mpd" | "f4m" | "ism") => {}
                _ if u.ends_with(".ism/Manifest") => {}
                _ => formats.push(Format::http(&fid, &u, "mp4")),
            }
        }
    }
    Ok((formats, drm))
}

async fn extract_video(http: &Http, id: &str, url: &str) -> Result<Extracted> {
    if let Ok(v) = http.post_empty(&format!("https://tv2news.play.cf.eu-north-1-prod.vmnd.tv/api/v2/asset/{id}/play"), &[]).await {
        if let Some(m) = vimond_media(&v, id, url) {
            if m.formats.is_empty() {
                return Err(ExtractError::drm("TV 2"));
            }
            return Ok(Extracted::Video(m));
        }
    }
    let (formats, drm) = sumo_formats(http, id).await?;
    if formats.is_empty() {
        return Err(if drm { ExtractError::drm("TV 2") } else { ExtractError::unavailable("TV 2: no streams for this video") });
    }
    let asset = http.get_json(&format!("https://sumo.tv2.no/rest/assets/{id}"), &[]).await.unwrap_or(Value::Null);
    let ts = jstr(&asset, &["live_broadcast_time"]).or_else(|| jstr(&asset, &["update_time"])).and_then(|t| unix_from_iso(&t));
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title: jstr(&asset, &["title"]).unwrap_or_else(|| id.to_string()),
        extractor: "TV2".into(),
        webpage_url: url.to_string(),
        description: jstr(&asset, &["description"]),
        duration: jnum(&asset, &["accurateDuration"]).or_else(|| jnum(&asset, &["duration"])),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        is_live: asset["live"].as_bool(),
        formats,
        ..Default::default()
    }))
}

/// The asset ids of the videos an article holds.
fn article_assets(html: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let unesc = html_unescape(html);
    let pats = [
        r#"data-assetid=["'](\d+)"#,
        r#"(?:TV2ContentboxVideo|TV2\.TV2Video\d*)\(\{[^)]*?assetId["']?\s*:\s*["']?(\d+)"#,
        r#""assetId":\[0,"(\d+)"\]"#,
        r#"tv2\.no/video/[^"'\s<]+?/(?:[A-Za-z0-9]{10}-)?(\d{6,})"#,
    ];
    for p in pats {
        for c in Regex::new(p).unwrap().captures_iter(&unesc) {
            let id = c[1].to_string();
            if !out.contains(&id) {
                out.push(id);
            }
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Video(id) => extract_video(http, &id, url).await,
        Kind::Article(id) => {
            let (_, html) = http.get_text(url, &[]).await?;
            let assets: Vec<String> = article_assets(&html).into_iter().filter(|a| *a != id).collect();
            if assets.is_empty() {
                return Err(ExtractError::unavailable("TV 2: no video in this article"));
            }
            let strip = |s: String| s.trim_end_matches(" - TV2.no").to_string();
            Ok(Extracted::Playlist(Playlist {
                id: id.clone(),
                title: meta(&html, &["og:title"]).map(strip).or_else(|| search(&html, &[r"<title>([^<]+)</title>"])).unwrap_or(id),
                extractor: "TV2Article".into(),
                webpage_url: url.to_string(),
                entries: assets.into_iter().map(|a| Entry { url: format!("https://www.tv2.no/v/{a}"), id: Some(a), ..Default::default() }).collect(),
                ..Default::default()
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_answers() {
        assert_eq!(kind("http://www.tv2.no/v/1791207/"), Some(Kind::Video("1791207".into())));
        assert_eq!(kind("http://www.tv2.no/v2/916509"), Some(Kind::Video("916509".into())));
        assert_eq!(kind("https://www.tv2.no/video/nyhetene/her-kolliderer-romsonden-med-asteroiden/1791207/"), Some(Kind::Video("1791207".into())));
        assert_eq!(kind("https://www.tv2.no/video/nyheter/fikk-det-aller-siste-juletreet-i-bergen/hxgxslwGjv-20376778"), Some(Kind::Video("20376778".into())));
        assert_eq!(kind("https://www.tv2.no/underholdning/forraeder/katarina-flatland-angrer-etter-forraeder-exit/15095188/"), Some(Kind::Article("15095188".into())));
        assert_eq!(kind("http://www.tv2.no/a/6930542"), Some(Kind::Article("6930542".into())));
        assert!(kind("https://www.tv2.no/nyheter").is_none());
        assert!(kind("https://www.tv2.no/video/kategori/nyheter").is_none());
        let v = serde_json::json!({"data": [{"assetId": "20376778", "assetTitle": "Juletre", "duration": 59.52, "transmissionTime": "2026-12-22T19:30:36.000+00:00",
            "isDrmProtected": false, "isLive": false, "recommendedStream": {"mediaFormat": "hls", "manifest": {"uri": "https://x/a.m3u8"}}}]});
        let m = vimond_media(&v, "1", "https://x").unwrap();
        assert_eq!((m.id.as_str(), m.title.as_str(), m.formats.len(), m.upload_date.as_deref()), ("20376778", "Juletre", 1, Some("20261222")));
        let html = r#"<div data-assetid="123456"></div> props="{&quot;assetId&quot;:[0,&quot;20376778&quot;]}"
            TV2.TV2Video2({"container":15122359,"assetId":"1788860","isMobile":false})"#;
        assert_eq!(article_assets(html), vec!["123456".to_string(), "1788860".into(), "20376778".into()]);
    }
}
