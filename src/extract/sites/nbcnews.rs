//! NBC News, TODAY and MSNBC pages (`nbcnews.com/.../video/<slug>-<id>`, articles with a lead video), read from the
//! page's Next.js state: the HLS ladder and the MP4 file NBC's player uses, with captions.

use crate::extract::util::{date_from_unix, host, jnum, jpath, json_after_re, jstr, parse_duration, path_parts, unix_from_iso, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle, Thumbnail};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

pub fn matches(url: &str) -> bool {
    matches!(host(url).as_str(), "nbcnews.com" | "today.com" | "msnbc.com") && !path_parts(url).is_empty()
}

/// The video a page's state describes: the video page's own, or an article's lead video.
fn video_of(state: &Value) -> Option<&Value> {
    jpath(state, &["video", "current"])
        .filter(|v| v.is_object())
        .or_else(|| jpath(state, &["article", "content", "0", "primaryMedia", "video"]).filter(|v| v.is_object()))
}

fn formats_from(v: &Value) -> Vec<Format> {
    let mut out: Vec<Format> = Vec::new();
    for a in v["videoAssets"].as_array().into_iter().flatten() {
        let Some(mut u) = jstr(a, &["publicUrl"]).filter(|u| u.starts_with("http")) else { continue };
        if u.contains("://link.theplatform.com/") && !u.contains("format=redirect") {
            u.push_str(if u.contains('?') { "&format=redirect" } else { "?format=redirect" });
        }
        if out.iter().any(|f| f.url == u) {
            continue;
        }
        let kind = jstr(a, &["format"]).unwrap_or_default();
        if kind == "M3U" || url_ext(&u).as_deref() == Some("m3u8") {
            out.push(Format::hls("hls", &u));
            continue;
        }
        let tbr = jnum(a, &["bitrate"]).map(|b| (b / 1000.0).round()).filter(|b| *b > 0.0);
        let id = match tbr {
            Some(t) => format!("{}-{}", kind.to_ascii_lowercase(), t as u64),
            None => kind.to_ascii_lowercase(),
        };
        let mut f = Format::http(if id.is_empty() { "mp4" } else { &id }, &u, "mp4");
        f.tbr = tbr;
        f.width = jnum(a, &["width"]).map(|x| x as u32);
        f.height = jnum(a, &["height"]).map(|x| x as u32);
        out.push(f);
    }
    out
}

fn subtitles_from(v: &Value) -> BTreeMap<String, Vec<Subtitle>> {
    let mut subs: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    if let Some(cc) = v["closedCaptioning"].as_object() {
        // WebVTT first: it is what players and muxers take most readily.
        for key in ["webvtt", "srt", "smptett"] {
            let Some(u) = cc.get(key).and_then(Value::as_str).filter(|u| u.starts_with("http")) else { continue };
            let ext = match key {
                "webvtt" => "vtt",
                "srt" => "srt",
                _ => "ttml",
            };
            subs.entry("en".into()).or_default().push(Subtitle { url: u.to_string(), ext: ext.into(), name: None });
        }
    }
    subs
}

/// The id at the end of a page link (`...-275690053840`, `...-n431456`).
fn url_id(url: &str) -> String {
    let last = path_parts(url).last().cloned().unwrap_or_default();
    last.rsplit('-').next().unwrap_or(&last).to_string()
}

fn media_from(v: &Value, page_url: &str) -> Result<Media> {
    let formats = formats_from(v);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("NBC News: this video has no playable stream"));
    }
    let id = jstr(v, &["mpxMetadata", "id"]).unwrap_or_else(|| url_id(page_url));
    let ts = jstr(v, &["date", "publishedAt"]).and_then(|d| unix_from_iso(&d));
    let thumb = jstr(v, &["primaryImage", "url", "primary"]);
    Ok(Media {
        id: id.clone(),
        title: jstr(v, &["headline", "primary"]).unwrap_or(id),
        extractor: "nbcnews".into(),
        webpage_url: jstr(v, &["url", "canonical"]).unwrap_or_else(|| page_url.to_string()),
        description: jstr(v, &["description", "primary"]),
        channel: jstr(v, &["source", "name"]),
        duration: jstr(v, &["duration"]).and_then(|d| parse_duration(&d)),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnails: thumb.clone().map(|url| vec![Thumbnail { url, width: None, height: None }]).unwrap_or_default(),
        thumbnail: thumb,
        subtitles: subtitles_from(v),
        formats,
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (page_url, html) = http.get_text(url, &[]).await?;
    static NEXT: OnceLock<Regex> = OnceLock::new();
    let marker = NEXT.get_or_init(|| Regex::new(r#"<script[^>]+id="__NEXT_DATA__"[^>]*>"#).unwrap());
    let next = json_after_re(&html, marker);
    let video = next.as_ref().and_then(|n| n.pointer("/props/initialState")).and_then(video_of);
    match video {
        Some(v) => Ok(Extracted::Video(media_from(v, &page_url)?)),
        // A page without NBC's own player may still embed one (YouTube and the like).
        None => super::generic::extract(http, &page_url).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_the_page_state() {
        assert!(matches("https://www.nbcnews.com/nightly-news/video/heavy-snow-brings-seattle-airport-to-a-standstill-275690053840"));
        assert!(!matches("https://www.nbcnews.com/"));
        let state = json!({"video": {"current": {
            "mpxMetadata": {"id": "275690053840"}, "headline": {"primary": "Heavy snow"}, "duration": "PT1M49S",
            "date": {"publishedAt": "2026-12-22T00:34:46.000Z"},
            "videoAssets": [
                {"format": "M3U", "publicUrl": "https://x/abs/index.m3u8", "bitrate": 4277000},
                {"format": "MPEG4", "publicUrl": "https://x/a_4500.mp4", "width": 1920, "height": 1080, "bitrate": 4277521}],
            "closedCaptioning": {"smptett": null, "srt": "https://x/a.srt", "webvtt": "https://x/a.vtt"}}}});
        let m = media_from(video_of(&state).unwrap(), "https://www.nbcnews.com/x/video/heavy-snow-275690053840").unwrap();
        assert_eq!(m.id, "275690053840");
        assert_eq!(m.duration, Some(109.0));
        assert_eq!(m.upload_date.as_deref(), Some("20261222"));
        assert_eq!(m.formats.iter().map(|f| f.format_id.as_str()).collect::<Vec<_>>(), vec!["hls", "mpeg4-4278"]);
        assert_eq!(m.subtitles["en"][0].ext, "vtt");
        let article = json!({"article": {"content": [{"primaryMedia": {"video": {"headline": {"primary": "A"}}}}]}});
        assert!(video_of(&article).is_some());
        assert_eq!(url_id("https://www.nbcnews.com/business/autos/volkswagen-scandal-n431456"), "n431456");
    }
}
