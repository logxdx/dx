//! Lumni (France Télévisions' school site): a video (`lumni.fr/video/<slug>`); the page names the France TV player id
//! (`data-factoryid`), whose DASH (desktop) and HLS (mobile) manifests come from France TV's `k7.ftven.fr`, signed by
//! its `hdfauth` token service, as France TV's own pages are. Videos limited to France answer GEO_BLOCKED elsewhere.

use super::common::{captures, media, search};
use crate::extract::util::{date_from_unix, enc, jstr, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Protocol, Result, Subtitle};
use serde_json::Value;

const VALID: &str = r"^https?://(?:www\.)?lumni\.fr/video/([\w-]+)";

pub fn matches(url: &str) -> bool {
    captures(VALID, url).is_some()
}

/// The manifest link signed by the token service the API names, or as is when there is none.
async fn signed(http: &Http, video: &Value, url: &str) -> String {
    let tok = jstr(video, &["token", "akamai"]).or_else(|| jstr(video, &["token"]));
    let Some(tok) = tok.filter(|t| t.starts_with("http")) else { return url.to_string() };
    let base = tok.split('?').next().unwrap_or(&tok);
    match http.get_json(&format!("{base}?format=json&url={}", enc(url)), &[]).await {
        Ok(v) => jstr(&v, &["url"]).unwrap_or_else(|| url.to_string()),
        Err(_) => url.to_string(),
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let slug = captures(VALID, url).and_then(|c| c[1].clone()).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page_url, html) = match http.get_text(url, &[]).await {
        Err(e) if e.code == "NOT_FOUND" => return Err(ExtractError::unavailable("Lumni: no such video")),
        r => r?,
    };
    let id = search(&html, &[r#"<div[^>]+data-factoryid\s*=\s*["']([^"']+)"#])
        .map(|s| s.split('@').next().unwrap_or(&s).to_string())
        .ok_or_else(|| ExtractError::unavailable("Lumni: no video on this page"))?;
    let mut formats = Vec::new();
    let (mut meta, mut info) = (Value::Null, Value::Null);
    let (mut geo, mut drm) = (false, false);
    for (device, browser) in [("desktop", "chrome"), ("mobile", "safari")] {
        let api = format!("https://k7.ftven.fr/videos/{id}?device_type={device}&browser={browser}&domain=www.lumni.fr");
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
        if info.is_null() {
            info = video.clone();
        }
        if video["drm"].as_bool() == Some(true) {
            drm = true;
            continue;
        }
        let Some(u) = jstr(video, &["url"]) else { continue };
        let u = signed(http, video, &u).await;
        let mut f = if u.contains(".mpd") {
            Format::dash("dash", &u)
        } else if u.contains(".m3u8") {
            Format::hls("hls", &u)
        } else {
            Format::http("mp4", &u, "mp4")
        };
        f.language = Some("fr".into());
        // France TV's HLS keeps its sound in a raw AAC stream beside MPEG-TS video; the DASH ladder joins cleanly.
        if f.protocol == Protocol::M3u8 {
            f.preference = Some(-1);
        }
        formats.push(f);
    }
    if formats.is_empty() {
        return Err(if geo {
            ExtractError::new("GEO_BLOCKED", "Lumni: this video plays only in France (try --proxy)")
        } else if drm {
            ExtractError::drm("Lumni")
        } else {
            ExtractError::unavailable("Lumni: no streams for this video")
        });
    }
    // Akamai refuses France-only programmes from elsewhere with a 403 marked `x-errortype: geo`.
    if let Ok(r) = http.client().get(&formats[0].url).header("User-Agent", &http.user_agent).send().await {
        if r.status().as_u16() == 403 && r.headers().get("x-errortype").and_then(|v| v.to_str().ok()) == Some("geo") {
            return Err(ExtractError::new("GEO_BLOCKED", "Lumni: this video plays only in France (try --proxy)"));
        }
    }
    let title = jstr(&meta, &["title"]).unwrap_or(slug);
    let title = match jstr(&meta, &["additional_title"]) {
        Some(sub) => format!("{title} - {sub}"),
        None => title,
    };
    let mut m = media(&id, &title, "Lumni", &page_url, formats);
    m.description = jstr(&meta, &["description"]);
    m.duration = info["duration"].as_f64();
    m.thumbnail = jstr(&meta, &["image_url"]);
    m.timestamp = jstr(&meta, &["broadcasted_at"]).and_then(|s| unix_from_iso(&s));
    m.upload_date = m.timestamp.map(date_from_unix);
    for s in meta["subtitles"].as_array().into_iter().flatten() {
        let Some(u) = jstr(s, &["url"]) else { continue };
        let lang = match jstr(s, &["lang"]).as_deref() {
            Some("qsm") | Some("fra") | None => "fr".to_string(),
            Some(l) => l.to_string(),
        };
        let ext = if u.ends_with(".vtt") { "vtt" } else if u.ends_with(".srt") { "srt" } else { "ttml" };
        m.subtitles.entry(lang).or_default().push(Subtitle { url: u, ext: ext.into(), name: None });
    }
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert!(matches("https://www.lumni.fr/video/l-homme-et-son-environnement-dans-la-revolution-industrielle"));
        assert!(matches("https://lumni.fr/video/la-revolution-industrielle"));
        assert!(!matches("https://www.lumni.fr/college/cinquieme"));
        let html = r#"<div class="player" data-factoryid="d379a772-0d57-4daa-b8db-8c080abf08de">"#;
        assert_eq!(search(html, &[r#"<div[^>]+data-factoryid\s*=\s*["']([^"']+)"#]).as_deref(), Some("d379a772-0d57-4daa-b8db-8c080abf08de"));
    }
}
