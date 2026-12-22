//! France Télévisions: `france.tv/.../<id>-<slug>.html` (programmes, replays, live channels) and video articles on
//! `francetvinfo.fr`. The page names the player's video id; `k7.ftven.fr` gives the DASH (desktop) and HLS (mobile)
//! manifests, which the CDN only serves signed by the `hdfauth` token service. Most programmes play only in France
//! (GEO_BLOCKED elsewhere); news bulletins and the live channels mostly play worldwide. DRM-only videos answer
//! DRM_PROTECTED.

use crate::extract::util::{date_from_unix, enc, host, jstr, path_parts, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle, Thumbnail};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

pub fn matches(url: &str) -> bool {
    let h = host(url);
    let last = path_parts(url).last().cloned().unwrap_or_default();
    match h.as_str() {
        "france.tv" | "francetvinfo.fr" | "france3-regions.francetvinfo.fr" => last.ends_with(".html"),
        _ => false,
    }
}

/// The player's video id in a france.tv or francetvinfo.fr page.
fn video_id(html: &str) -> Option<String> {
    static RES: OnceLock<Vec<Regex>> = OnceLock::new();
    let res = RES.get_or_init(|| {
        [
            // france.tv's Next.js data: `"options":{"id":"<uuid>"` (escaped inside a JS string).
            r#"options\\?"\s*:\s*\{\s*\\?"id\\?"\s*:\s*\\?"([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})"#,
            r#"data-cy=["']francetv-player-wrapper["'][^>]*\bid=["']([^"'@]+)"#,
            r#"<(?:div|button)[^>]+\bid=["']([^"'@]+)["'][^>]*data-cy=["']francetv-player-wrapper"#,
            r#"player\.load[^;]+src:\s*["']([^"'@]+)"#,
            r#"id-video=([^@"]+)@"#,
            r#"//videos\.francetv\.fr/video/([^@"]+)@"#,
            r#"(?:data-id|<figure[^<]+\bid)=["']([\da-f]{8}-[\da-f]{4}-[\da-f]{4}-[\da-f]{4}-[\da-f]{12})"#,
        ]
        .iter()
        .map(|p| Regex::new(p).unwrap())
        .collect()
    });
    res.iter().find_map(|re| re.captures(html).map(|c| c[1].to_string()))
}

/// The manifest URL signed by the token service named in `video.token`, or as is when there is none.
async fn signed(http: &Http, video: &Value, url: &str) -> String {
    let tok = jstr(video, &["token", "akamai"]).or_else(|| jstr(video, &["token"]));
    let Some(tok) = tok.filter(|t| t.starts_with("http")) else { return url.to_string() };
    let base = tok.split('?').next().unwrap_or(&tok);
    match http.get_json(&format!("{base}?format=json&url={}", enc(url)), &[]).await {
        Ok(v) => jstr(&v, &["url"]).unwrap_or_else(|| url.to_string()),
        Err(_) => url.to_string(),
    }
}

/// Whether the CDN refuses `url` with Akamai's geo error.
async fn geo_refused(http: &Http, url: &str) -> bool {
    match http.client().get(url).header("User-Agent", &http.user_agent).send().await {
        Ok(r) => r.status().as_u16() == 403 && r.headers().get("x-errortype").and_then(|v| v.to_str().ok()) == Some("geo"),
        Err(_) => false,
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (page_url, html) = http.get_text(url, &[]).await?;
    let id = video_id(&html).ok_or_else(|| ExtractError::unavailable("France TV: no video on this page"))?;
    let domain = host(&page_url);
    let domain = if domain == "france.tv" { "www.france.tv".to_string() } else { format!("www.{domain}") };
    let mut formats = Vec::new();
    let mut meta = Value::Null;
    let mut video_meta = Value::Null;
    let mut drm = false;
    let mut geo = false;
    let mut last_url = None;
    for (device, browser) in [("desktop", "chrome"), ("mobile", "safari")] {
        let api = format!("https://k7.ftven.fr/videos/{id}?device_type={device}&browser={browser}&domain={domain}");
        let Ok((_, d)) = http.get_json_status(&api, &[]).await else { continue };
        if meta.is_null() && d["meta"].is_object() {
            meta = d["meta"].clone();
        }
        let video = &d["video"];
        if !video.is_object() {
            match d["code"].as_i64() {
                Some(2009) => geo = true,
                Some(2015 | 2017 | 2019) => drm = true,
                _ => {}
            }
            continue;
        }
        if video_meta.is_null() {
            video_meta = video.clone();
        }
        if video["drm"].as_bool() == Some(true) {
            drm = true;
            continue;
        }
        let Some(u) = jstr(video, &["url"]) else { continue };
        let u = signed(http, video, &u).await;
        last_url = Some(u.clone());
        let fid = jstr(video, &["format"]).unwrap_or_default();
        let mut f = if u.contains(".mpd") {
            Format::dash(if fid.is_empty() { "dash" } else { &fid }, &u)
        } else if u.contains(".m3u8") {
            Format::hls(if fid.is_empty() { "hls" } else { &fid }, &u)
        } else if u.contains(".mp4") {
            Format::http(if fid.is_empty() { "mp4" } else { &fid }, &u, "mp4")
        } else {
            continue;
        };
        // The French soundtrack rather than audio description (`qad`).
        f.language = Some("fr".into());
        // The HLS ladder keeps its sound in a separate raw AAC stream next to MPEG-TS video, which dx can't join;
        // the DASH one (fragmented MP4) joins.
        if f.protocol == crate::extract::Protocol::M3u8 {
            f.preference = Some(-1);
        }
        formats.push(f);
    }
    if geo {
        return Err(ExtractError::new("GEO_BLOCKED", "France TV: this video plays only in France (try --proxy)"));
    }
    if formats.is_empty() && drm {
        return Err(ExtractError::drm("France TV"));
    }
    if let Some(u) = &last_url {
        if geo_refused(http, u).await {
            return Err(ExtractError::new("GEO_BLOCKED", "France TV: this video plays only in France (try --proxy)"));
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("France TV: no streams for this video"));
    }
    let mut subtitles = std::collections::BTreeMap::new();
    for s in meta["subtitles"].as_array().into_iter().flatten() {
        let Some(u) = jstr(s, &["url"]) else { continue };
        // `qsm` is the French track for the deaf and hard of hearing.
        let lang = match jstr(s, &["lang"]).as_deref() {
            Some("qsm") | Some("fra") | None => "fr".to_string(),
            Some(l) => l.to_string(),
        };
        let ext = if u.ends_with(".vtt") { "vtt" } else if u.ends_with(".srt") { "srt" } else { "ttml" };
        subtitles.entry(lang).or_insert_with(Vec::new).push(Subtitle { url: u, ext: ext.into(), name: None });
    }
    let ts = jstr(&meta, &["broadcasted_at"]).and_then(|s| unix_from_iso(&s));
    let title = jstr(&meta, &["title"]).unwrap_or(id.clone());
    let title = match jstr(&meta, &["additional_title"]) {
        Some(sub) => format!("{title} - {sub}"),
        None => title,
    };
    let thumb = jstr(&meta, &["image_url"]);
    Ok(Extracted::Video(Media {
        id,
        title,
        extractor: "francetv".into(),
        webpage_url: page_url,
        description: jstr(&meta, &["description"]),
        duration: video_meta["duration"].as_f64(),
        is_live: video_meta["is_live"].as_bool(),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), width: None, height: None }).collect(),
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
    fn links_and_ids() {
        assert!(matches("https://www.france.tv/france-2/journal-20h00/9151408-edition-du-lundi-21-decembre-2026.html"));
        assert!(matches("https://www.francetvinfo.fr/politique/x/video-abc_123.html"));
        assert!(!matches("https://www.france.tv/france-2/journal-20h00/"));
        let page = r#"self.__next_f.push([1,"{\"options\":{\"id\":\"4acb54c0-b54f-4ee7-bc51-79281e3947d1\",\"x\":1}"])"#;
        assert_eq!(video_id(page).as_deref(), Some("4acb54c0-b54f-4ee7-bc51-79281e3947d1"));
        assert_eq!(video_id(r#"<div data-cy="francetv-player-wrapper" id="abc-123"></div>"#).as_deref(), Some("abc-123"));
    }
}
