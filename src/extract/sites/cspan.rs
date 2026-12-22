//! C-SPAN programmes and clips (`c-span.org/program/<category>/<slug>/<id>`, `c-span.org/clip/...`). The page's
//! JSON-LD `VideoObject` names the HLS playlist; yt-dlp's older `jwsetup` path (the pre-2025 `video/?<id>` pages) is
//! gone from the site.

use crate::extract::util::{date_from_unix, html_unescape, host, json_ld, jstr, meta, parse_duration, path_parts, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};
use serde_json::Value;

fn video_id(url: &str) -> Option<String> {
    if host(url) != "c-span.org" {
        return None;
    }
    let p = path_parts(url);
    if !matches!(p.first().map(String::as_str), Some("program" | "clip")) || p.len() < 3 {
        return None;
    }
    let id = p.last()?;
    id.chars().all(|c| c.is_ascii_digit()).then(|| id.clone())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// The page's `VideoObject`, top-level or under a `video` key.
fn video_object(html: &str) -> Option<Value> {
    json_ld(html).into_iter().find_map(|v| {
        if v["@type"].as_str() == Some("VideoObject") {
            Some(v)
        } else if v["video"]["contentUrl"].is_string() {
            Some(v["video"].clone())
        } else {
            None
        }
    })
}

/// Whether the first segment of the master playlist's first rendition can be fetched (C-SPAN's CloudFront answers
/// 403 without the cookies the site's player API hands out).
async fn segments_open(http: &Http, master: &str) -> bool {
    let first_uri = |text: &str| text.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with('#')).map(str::to_string);
    let Ok((base, m)) = http.get_text(master, &[]).await else { return false };
    let Some(variant) = first_uri(&m) else { return false };
    let variant = crate::extract::util::url_join(&base, &variant);
    let Ok((vbase, pl)) = http.get_text(&variant, &[]).await else { return false };
    let Some(seg) = first_uri(&pl) else { return true };
    http.probe(&crate::extract::util::url_join(&vbase, &seg), &[("Range", "bytes=0-0")]).await.is_ok()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page_url, html) = http.get_text(url, &[]).await?;
    if html.trim().is_empty() {
        // AWS WAF answers a request it wants to challenge with an empty 202.
        return Err(ExtractError::blocked("C-SPAN"));
    }
    let v = video_object(&html).ok_or_else(|| ExtractError::unavailable("C-SPAN: no video on this page"))?;
    let src = jstr(&v, &["contentUrl"]).ok_or_else(|| ExtractError::unavailable("C-SPAN: no video on this page"))?;
    let path = src.split('?').next().unwrap_or(&src);
    let f = if path.ends_with(".m3u8") { Format::hls("hls", &src) } else { Format::http("http", &src, "mp4") };
    if f.protocol == crate::extract::Protocol::M3u8 && !segments_open(http, &src).await {
        return Err(ExtractError::new(
            "BLOCKED",
            "C-SPAN: the video CDN refuses the stream's segments; the site's player gets access from an API behind an \
             AWS WAF bot check, which dx doesn't solve (try --cookies from a browser session that played the video)",
        ));
    }
    let ts = jstr(&v, &["uploadDate"]).and_then(|s| unix_from_iso(&s));
    let thumbs: Vec<Thumbnail> = match &v["thumbnailUrl"] {
        Value::String(s) => vec![Thumbnail { url: s.clone(), width: None, height: None }],
        Value::Array(a) => a.iter().filter_map(Value::as_str).map(|s| Thumbnail { url: s.into(), width: None, height: None }).collect(),
        _ => Vec::new(),
    };
    Ok(Extracted::Video(Media {
        id,
        title: jstr(&v, &["name"]).or_else(|| meta(&html, &["og:title"])).map(|t| html_unescape(&t)).unwrap_or_default(),
        extractor: "cspan".into(),
        webpage_url: page_url,
        description: jstr(&v, &["description"]).or_else(|| meta(&html, &["og:description", "description"])),
        duration: jstr(&v, &["duration"]).and_then(|d| parse_duration(&d)),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnail: thumbs.first().map(|t| t.url.clone()),
        thumbnails: thumbs,
        http_headers: [("Referer".to_string(), url.to_string())].into_iter().collect(),
        formats: vec![f],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_ld() {
        assert_eq!(video_id("https://www.c-span.org/program/news-conference/house-democratic-leader/688950").as_deref(), Some("688950"));
        assert_eq!(video_id("https://www.c-span.org/congress/"), None);
        let h = r#"<script type="application/ld+json">{"video":{"contentUrl":"https://m3u8-0.c-spanvideo.org/program/program.688950.tsc.m3u8","@type":"VideoObject","name":"X"}}</script>"#;
        assert_eq!(video_object(h).and_then(|v| jstr(&v, &["name"])).as_deref(), Some("X"));
    }
}
