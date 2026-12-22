//! The Independent (`independent.co.uk`, `the-independent.com`): pages with a lead video (Independent TV, articles),
//! read from the article's JSON-LD `video`. The file is on EX.CO's CDN, which also keeps the HLS ladder next to it.
//! (A page lists the HLS links of every other video in its rails too, which are not this video.)

use crate::extract::util::{date_from_unix, host, json_ld, jstr, parse_duration, path_parts, unix_from_iso, url_ext};
use crate::extract::{Extracted,Format, Http, Media, Result, Thumbnail};
use serde_json::Value;

pub fn matches(url: &str) -> bool {
    matches!(host(url).as_str(), "independent.co.uk" | "the-independent.com")
        && path_parts(url).last().is_some_and(|l| l.ends_with(".html") && l.contains("-b"))
}

fn first_str(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Array(a) => a.iter().find_map(|x| first_str(Some(x))),
        _ => None,
    }
}

/// The article's lead video in its JSON-LD.
fn lead_video(html: &str) -> Option<Value> {
    json_ld(html).into_iter().find_map(|item| {
        let v = if jstr(&item, &["@type"]).as_deref() == Some("VideoObject") { Some(item.clone()) } else { item.get("video").cloned() };
        v.filter(|v| jstr(v, &["contentUrl"]).is_some())
    })
}

/// For a rendition on EX.CO's CDN (`.../<video>/720p.mp4`): its HLS master (`.../<video>/master.m3u8`).
fn exco_master(src: &str) -> Option<String> {
    let h = host(src);
    if !(h == "ex.co" || h.ends_with(".ex.co")) {
        return None;
    }
    let (dir, _) = src.split('?').next()?.rsplit_once('/')?;
    let dir = dir.replacen("://large-cdn.ex.co/", "://cdn.ex.co/", 1);
    Some(format!("{dir}/master.m3u8"))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (page_url, html) = http.get_text(url, &[]).await?;
    let Some(v) = lead_video(&html) else {
        // No video of its own; an embedded player (YouTube and the like) may still be there.
        return super::generic::extract(http, &page_url).await;
    };
    let src = jstr(&v, &["contentUrl"]).unwrap_or_default();
    let mut formats = Vec::new();
    if let Some(m) = exco_master(&src) {
        // Only offered when it is there: the engine would otherwise fail on it before trying the MP4.
        if http.peek(&m, &[]).await.is_ok() {
            formats.push(Format::hls("hls", &m));
        }
    }
    let ext = url_ext(&src).unwrap_or_else(|| "mp4".into());
    if ext == "m3u8" {
        formats.push(Format::hls("hls", &src));
    } else {
        let label = src.rsplit('/').next().unwrap_or("").trim_end_matches(&format!(".{ext}")).to_string();
        let mut f = Format::http(if label.is_empty() { "mp4" } else { &label }, &src, &ext);
        f.height = label.strip_suffix('p').and_then(|h| h.parse().ok());
        formats.push(f);
    }
    let ts = jstr(&v, &["uploadDate"]).and_then(|t| unix_from_iso(&t));
    let thumb = first_str(v.get("thumbnailUrl"));
    let id = path_parts(&page_url).last().map(|l| l.trim_end_matches(".html").to_string()).unwrap_or_default();
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(&v, &["name"]).unwrap_or(id),
        extractor: "independent".into(),
        webpage_url: page_url,
        description: jstr(&v, &["description"]),
        duration: jstr(&v, &["duration"]).and_then(|d| parse_duration(&d)),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnails: thumb.clone().map(|url| vec![Thumbnail { url, width: None, height: None }]).unwrap_or_default(),
        thumbnail: thumb,
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lead_video_and_master() {
        assert!(matches("https://www.independent.co.uk/tv/lifestyle/stacey-solomon-new-house-bedroom-video-b3046554.html"));
        assert!(!matches("https://www.independent.co.uk/topic/video"));
        let html = r#"<script type="application/ld+json">{"@type":"NewsArticle","video":{"@type":"VideoObject","name":"Stacey",
            "uploadDate":"2026-09-08T12:09:14.000Z","duration":"PT2M",
            "contentUrl":"https://large-cdn.ex.co/transformations-account/production/99/7a00/720p.mp4"}}</script>"#;
        let v = lead_video(html).unwrap();
        assert_eq!(jstr(&v, &["name"]).as_deref(), Some("Stacey"));
        assert_eq!(
            exco_master("https://large-cdn.ex.co/transformations-account/production/99/7a00/720p.mp4").as_deref(),
            Some("https://cdn.ex.co/transformations-account/production/99/7a00/master.m3u8")
        );
        assert_eq!(exco_master("https://example.com/a.mp4"), None);
    }
}
