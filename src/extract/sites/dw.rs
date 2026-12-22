//! DW (Deutsche Welle) video and audio pages (`dw.com/<lang>/<slug>/video-<id>`, `.../audio-<id>`), read from the
//! page's JSON-LD `VideoObject`/`AudioObject`: the HLS ladder (or the MP3) of the page's own media. The page also
//! lists the HLS links of its "more videos" rail, which are not this video.

use crate::extract::util::{date_from_unix, host, json_ld, jstr, parse_duration, path_parts, unix_from_iso, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};
use serde_json::Value;

/// (`video` or `audio`, id).
fn page(url: &str) -> Option<(String, String)> {
    if host(url) != "dw.com" {
        return None;
    }
    let last = path_parts(url).last()?.clone();
    let (kind, id) = last.split_once('-')?;
    (matches!(kind, "video" | "audio" | "av") && !id.is_empty() && id.chars().all(|c| c.is_ascii_digit())).then(|| (kind.to_string(), id.to_string()))
}

pub fn matches(url: &str) -> bool {
    page(url).is_some()
}

fn first_str(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Array(a) => a.iter().find_map(|x| first_str(Some(x))),
        _ => None,
    }
}

fn media_from(item: &Value, id: &str, page_url: &str) -> Option<Media> {
    let src = jstr(item, &["contentUrl"]).filter(|u| u.starts_with("http"))?;
    let audio = jstr(item, &["@type"]).as_deref() == Some("AudioObject");
    let f = match url_ext(&src).as_deref() {
        Some("m3u8") => Format::hls("hls", &src),
        Some(ext) if audio || matches!(ext, "mp3" | "m4a") => Format::http(ext, &src, ext).audio_only(if ext == "mp3" { "mp3" } else { "mp4a.40.2" }),
        ext => Format::http("mp4", &src, ext.unwrap_or("mp4")),
    };
    let ts = jstr(item, &["uploadDate"]).and_then(|t| unix_from_iso(&t));
    let thumb = first_str(item.get("thumbnailUrl"));
    Some(Media {
        id: id.to_string(),
        title: jstr(item, &["name"]).unwrap_or_else(|| id.to_string()),
        extractor: "dw".into(),
        webpage_url: page_url.to_string(),
        description: jstr(item, &["description"]),
        duration: jstr(item, &["duration"]).and_then(|d| parse_duration(&d)),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnails: thumb.clone().map(|url| vec![Thumbnail { url, width: None, height: None }]).unwrap_or_default(),
        thumbnail: thumb,
        formats: vec![f],
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (_, id) = page(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page_url, html) = http.get_text(url, &[]).await?;
    json_ld(&html)
        .iter()
        .filter(|i| matches!(jstr(i, &["@type"]).as_deref(), Some("VideoObject" | "AudioObject")))
        .find_map(|i| media_from(i, &id, &page_url))
        .map(Extracted::Video)
        .ok_or_else(|| ExtractError::unavailable("DW: no media on this page (it may have expired)"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_and_json_ld() {
        assert_eq!(
            page("https://www.dw.com/en/serbias-eu-neighbors-help-clean-up-investigate-baric-explosions/video-80272257"),
            Some(("video".into(), "80272257".into()))
        );
        assert!(page("https://www.dw.com/en/legal-notice/a-63500643").is_none());
        let html = r#"<script type="application/ld+json">{"@context":"https://schema.org","@type":"VideoObject","name":"Serbia",
            "thumbnailUrl":["https://static.dw.com/image/80269130_804.jpeg"],"uploadDate":"2026-12-21T17:47:38.535Z","duration":"PT2M24S",
            "contentUrl":"https://hlsvod.dw.com/i/vps/webvideos/ENG/x_,AVC_480x270,AVC_1920x1080,.mp4.csmil/master.m3u8"}</script>"#;
        let item = &json_ld(html)[0];
        let m = media_from(item, "80272257", "https://www.dw.com/en/x/video-80272257").unwrap();
        assert_eq!((m.duration, m.upload_date.as_deref(), m.formats[0].format_id.as_str()), (Some(144.0), Some("20261221"), "hls"));
    }
}
