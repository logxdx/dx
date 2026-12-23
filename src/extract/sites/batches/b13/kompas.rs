//! Kompas.com videos (`video.kompas.com/<kind>/<n>/<slug>`). The page's JSON-LD `VideoObject` names the MP4 file
//! (Kompas's current player); older videos played through Jixie, whose public stream API (as yt-dlp's Jixie base reads
//! it) is asked when the page has none.

use super::common::{cap, clean_html};
use crate::extract::util::{date_from_iso, jnum, jstr, json_ld, meta, parse_duration, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

fn ids(url: &str) -> Option<(String, String)> {
    let re = crate::extract::util::regex_cached(r"^https?://video\.kompas\.com/\w+/(\d+)/([\w-]+)").ok()?;
    let c = re.captures(url)?;
    Some((c[1].to_string(), c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    ids(url).is_some()
}

fn video_object(page: &str) -> Option<Value> {
    json_ld(page).into_iter().find_map(|v| {
        if jstr(&v, &["@type"]).as_deref() == Some("VideoObject") {
            return Some(v);
        }
        // A NewsArticle that carries its video.
        let video = v.get("video")?;
        let video = if let Some(a) = video.as_array() { a.first()?.clone() } else { video.clone() };
        jstr(&video, &["contentUrl"]).is_some().then_some(video)
    })
}

/// A Jixie stream API answer as formats (HLS or plain files); DRM-only streams are left out.
fn jixie_formats(data: &Value) -> (Vec<Format>, bool) {
    let drm = data["drm"].as_bool() == Some(true) || data["drm"].is_object();
    let mut out = Vec::new();
    for s in data["streams"].as_array().into_iter().flatten() {
        let Some(u) = jstr(s, &["url"]).filter(|u| u.starts_with("http")) else { continue };
        if jstr(s, &["type"]).as_deref() == Some("HLS") {
            if !drm {
                out.push(Format::hls("hls", &u));
            }
        } else {
            let mut f = Format::http(&format!("http-{}", out.len()), &u, "mp4");
            f.width = jnum(s, &["width"]).map(|w| w as u32);
            f.height = jnum(s, &["height"]).map(|h| h as u32);
            out.push(f);
        }
    }
    (out, drm)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (id, slug) = ids(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http.get_text(url, &[]).await?;
    let mut m = Media {
        id: id.clone(),
        title: meta(&page, &["og:title", "twitter:title"]).unwrap_or_else(|| slug.clone()),
        extractor: "KompasVideo".into(),
        webpage_url: url.split('?').next().unwrap_or(url).to_string(),
        description: meta(&page, &["description", "og:description", "twitter:description"]),
        thumbnail: meta(&page, &["og:image"]),
        ..Default::default()
    };
    if let Some(v) = video_object(&page).filter(|v| jstr(v, &["contentUrl"]).is_some()) {
        let src = jstr(&v, &["contentUrl"]).unwrap_or_default();
        m.formats.push(if src.contains(".m3u8") { Format::hls("hls", &src) } else { Format::http("mp4", &src, "mp4") });
        if let Some(t) = jstr(&v, &["name"]) {
            m.title = t;
        }
        m.description = jstr(&v, &["description"]).or(m.description);
        m.duration = jstr(&v, &["duration"]).and_then(|d| parse_duration(&d));
        m.thumbnail = jstr(&v, &["thumbnailUrl"]).or_else(|| jstr(&v, &["thumbnailUrl", "0"])).or(m.thumbnail);
        if let Some(d) = jstr(&v, &["uploadDate"]) {
            m.timestamp = unix_from_iso(&d);
            m.upload_date = date_from_iso(&d);
        }
        return Ok(Extracted::Video(m));
    }
    // Jixie, as yt-dlp's extractor reads it.
    let api = format!("https://apidam.jixie.io/api/public/stream?metadata=full&video_id={id}");
    let r = http.get_json(&api, &[]).await.map_err(|e| ExtractError::unavailable(format!("Kompas: the page names no video and Jixie did not answer ({})", e.message)))?;
    let data = &r["data"];
    let (formats, drm) = jixie_formats(data);
    if formats.is_empty() {
        return Err(if drm { ExtractError::drm("Kompas (Jixie)") } else { ExtractError::unavailable("Kompas: Jixie gave no stream") });
    }
    m.formats = formats;
    if let Some(t) = jstr(data, &["title"]) {
        m.title = t;
    }
    m.description = jstr(data, &["metadata", "description"]).map(|d| clean_html(&d)).filter(|d| !d.is_empty()).or(m.description);
    m.duration = jnum(data, &["metadata", "duration"]);
    m.uploader_id = jstr(data, &["owner_id"]);
    m.tags = jstr(data, &["metadata", "keywords"]).map(|k| k.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()).unwrap_or_default();
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls_and_parsing() {
        assert_eq!(
            ids("https://video.kompas.com/watch/164474/kim-jong-un-siap-kirim-nuklir-lawan-as-dan-korsel"),
            Some(("164474".into(), "kim-jong-un-siap-kirim-nuklir-lawan-as-dan-korsel".into()))
        );
        assert!(ids("https://www.kompas.com/tren/read/2024/01/01/x").is_none());
        let page = r#"<script type="application/ld+json">{"@context":"https://schema.org","@graph":[{"@type":"NewsArticle","video":[{"@type":"VideoObject","name":"V","contentUrl":"https://a/b.mp4","duration":"PT2M35S"}]}]}</script>"#;
        let v = video_object(page).unwrap();
        assert_eq!(jstr(&v, &["contentUrl"]).as_deref(), Some("https://a/b.mp4"));
        let (f, drm) = jixie_formats(&json!({"streams":[{"type":"HLS","url":"https://a/m.m3u8"},{"type":"MP4","url":"https://a/v.mp4","height":720}]}));
        assert!(!drm);
        assert_eq!(f.len(), 2);
        assert_eq!(f[1].height, Some(720));
    }
}
