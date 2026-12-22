//! ARD Mediathek (`ardmediathek.de/video/.../<id>`, `/player/<id>`, `/live/<id>`), through the page gateway the
//! site's player reads: the MP4 renditions and HLS ladder of every stream (main, sign language; standard audio,
//! audio description, clear speech) and the subtitles. Most films play only in Germany, Austria and Switzerland:
//! those answer GEO_BLOCKED from elsewhere.

use crate::extract::util::{date_from_unix, host, jnum, jstr, path_parts, unix_from_iso, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle, Thumbnail};
use serde_json::Value;
use std::collections::BTreeMap;

pub fn matches(url: &str) -> bool {
    item_id(url).is_some()
}

fn item_id(url: &str) -> Option<String> {
    if !matches!(host(url).as_str(), "ardmediathek.de" | "beta.ardmediathek.de") {
        return None;
    }
    let p = path_parts(url);
    // `/video/...`, `/player/...`, `/live/...`, optionally after a channel segment (`/ard/video/...`).
    let k = p.iter().position(|s| matches!(s.as_str(), "video" | "player" | "live"))?;
    if k > 1 || p.len() < k + 2 {
        return None;
    }
    let id = p.last()?;
    (id.len() >= 6 && id.chars().all(|c| c.is_ascii_alphanumeric())).then(|| id.clone())
}

/// Every stream's renditions as formats; the main picture with the broadcast sound ranks first.
fn formats_from(media: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    for stream in media["streams"].as_array().into_iter().flatten() {
        let kind = jstr(stream, &["kind"]).unwrap_or_else(|| "main".into());
        for m in stream["media"].as_array().into_iter().flatten() {
            let Some(u) = jstr(m, &["url"]).filter(|u| u.starts_with("http")) else { continue };
            let audio_kind = jstr(m, &["audios", "0", "kind"]).unwrap_or_else(|| "standard".into());
            let lang = jstr(m, &["audios", "0", "languageCode"]).unwrap_or_else(|| "deu".into());
            let pref = if kind == "main" { 0 } else { -10 } + if audio_kind == "standard" { 0 } else { -5 };
            let tag = if audio_kind == "standard" { kind.clone() } else { format!("{kind}-{audio_kind}") };
            let is_hls = url_ext(&u).as_deref() == Some("m3u8") || jstr(m, &["mimeType"]).is_some_and(|t| t.contains("mpegurl"));
            let mut f = if is_hls {
                Format::hls(&format!("hls-{tag}"), &u)
            } else {
                let mut f = Format::http(&format!("http-{tag}-{}p", jnum(m, &["maxVResolutionPx"]).unwrap_or(0.0)), &u, "mp4");
                f.width = jnum(m, &["maxHResolutionPx"]).map(|w| w as u32);
                f.height = jnum(m, &["maxVResolutionPx"]).map(|h| h as u32);
                f.vcodec = jstr(m, &["videoCodec"]).map(|c| if c == "H.264" { "avc1".into() } else { c });
                f.format_note = jstr(m, &["forcedLabel"]);
                f
            };
            f.language = Some(if audio_kind == "standard" { lang } else { format!("{lang}-{audio_kind}") });
            f.preference = Some(pref);
            out.push(f);
        }
    }
    out
}

fn subtitles_from(media: &Value) -> BTreeMap<String, Vec<Subtitle>> {
    let mut subs: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for s in media["subtitles"].as_array().into_iter().flatten() {
        let lang = jstr(s, &["languageCode"]).unwrap_or_else(|| "deu".into());
        for src in s["sources"].as_array().into_iter().flatten() {
            let Some(u) = jstr(src, &["url"]) else { continue };
            let ext = match jstr(src, &["kind"]).as_deref() {
                Some("webvtt") => "vtt",
                Some("ebutt") => "ttml",
                _ => continue,
            };
            subs.entry(lang.clone()).or_default().push(Subtitle { url: u, ext: ext.into(), name: None });
        }
    }
    subs
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let display_id = item_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let page: Value = http
        .get_json(&format!("https://api.ardmediathek.de/page-gateway/pages/ard/item/{display_id}?embedded=false&mcV6=true"), &[])
        .await?;
    let widgets = page["widgets"].as_array().cloned().unwrap_or_default();
    let player = widgets
        .iter()
        .find(|w| matches!(w["type"].as_str(), Some("player_ondemand" | "player_live")))
        .ok_or_else(|| ExtractError::unavailable("ARD Mediathek: no video on this page"))?;
    if player["blockedByFsk"].as_bool() == Some(true) {
        return Err(ExtractError::login("ARD Mediathek: only for age-verified users, or after 22:00 (German time)"));
    }
    let is_live = player["type"].as_str() == Some("player_live");
    let media = &player["mediaCollection"]["embedded"];
    let formats = formats_from(media);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("ARD Mediathek: no streams for this video (expired or not yet online)"));
    }
    // Outside Germany, Austria and Switzerland the CDN redirects geo-blocked files to a placeholder clip.
    if media["isGeoBlocked"].as_bool() == Some(true) {
        if let Some(f) = formats.iter().find(|f| f.protocol == crate::extract::Protocol::Https) {
            if let Ok((final_url, _, _)) = http.probe(&f.url, &[("Range", "bytes=0-0")]).await {
                if final_url.contains("geoblocking") {
                    return Err(ExtractError::new("GEO_BLOCKED", "ARD Mediathek: this video plays only in Germany, Austria and Switzerland (try --proxy)"));
                }
            }
        }
    }
    let meta = &media["meta"];
    let id = jnum(&page, &["tracking", "atiCustomVars", "contentId"]).map(|n| (n as u64).to_string()).unwrap_or(display_id.clone());
    let ts = jstr(meta, &["broadcastedOnDateTime"]).and_then(|s| unix_from_iso(&s));
    let thumb = jstr(meta, &["images", "0", "url"]);
    let age = jstr(&page, &["fskRating"]).and_then(|s| s.trim_start_matches("FSK").parse().ok());
    Ok(Extracted::Video(Media {
        id,
        title: jstr(meta, &["title"]).or_else(|| jstr(&page, &["title"])).unwrap_or(display_id.clone()),
        extractor: "ard".into(),
        webpage_url: url.split(['?', '#']).next().unwrap_or(url).to_string(),
        description: jstr(meta, &["synopsis"]),
        channel: jstr(meta, &["clipSourceName"]),
        uploader: jstr(meta, &["publicationService", "name"]),
        duration: jnum(meta, &["durationSeconds"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), width: None, height: None }).collect(),
        thumbnail: thumb,
        is_live: Some(is_live),
        age_limit: age,
        subtitles: subtitles_from(media),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_formats() {
        assert_eq!(
            item_id("https://www.ardmediathek.de/video/filme-im-mdr/liebe-auf-vier-pfoten/mdr-fernsehen/Y3JpZDovL21kci5kZS9zZW5kdW5nLzI4MjA0MC80MjIwOTEtNDAyNTM0").as_deref(),
            Some("Y3JpZDovL21kci5kZS9zZW5kdW5nLzI4MjA0MC80MjIwOTEtNDAyNTM0")
        );
        assert_eq!(item_id("https://www.ardmediathek.de/ard/player/Y3JpZDovL3dkci5kZS9CZWl0cmFnLWQ2NDJjYWEzLTMwZWYtNGI4NS1iMTI2LTU1N2UxYTcxOGIzOQ/").as_deref(), Some("Y3JpZDovL3dkci5kZS9CZWl0cmFnLWQ2NDJjYWEzLTMwZWYtNGI4NS1iMTI2LTU1N2UxYTcxOGIzOQ"));
        assert_eq!(item_id("https://www.ardmediathek.de/sendung/die-fallers/Y3JpZDovL3N3ci5kZS8yMzAyMDQ4"), None);
        let m = serde_json::json!({"streams": [{"kind": "main", "media": [
            {"url": "https://x/a_1280x720.mp4", "mimeType": "video/mp4", "audios": [{"kind": "standard", "languageCode": "deu"}], "maxHResolutionPx": 1280, "maxVResolutionPx": 720},
            {"url": "https://x/master.m3u8", "mimeType": "application/vnd.apple.mpegurl", "audios": [{"kind": "audio-description", "languageCode": "deu"}]}
        ]}], "subtitles": [{"languageCode": "deu", "sources": [{"kind": "webvtt", "url": "https://x/s.vtt"}]}]});
        let f = formats_from(&m);
        assert_eq!(f[0].height, Some(720));
        assert_eq!(f[0].preference, Some(0));
        assert_eq!(f[1].format_id, "hls-main-audio-description");
        assert_eq!(f[1].preference, Some(-5));
        assert_eq!(subtitles_from(&m)["deu"][0].ext, "vtt");
    }
}
