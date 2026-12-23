//! Audi MediaTV (`audi-mediacenter.com/<en|de>/audimediatv/[video/]<slug>`): the page's `amtv-embed` element names
//! the video, whose HLS stream and MP4 versions come from the audimedia.tv video API. Live stages (`s`, `e`) are not
//! handled, as in yt-dlp. (The media center now redirects to audi.com and the API answers 404: kept for old links.)

use super::common::re;
use crate::extract::util::{jnum, jstr, unix_from_iso, date_from_unix};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;
use std::sync::OnceLock;

fn display_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?audi-mediacenter\.com/(?:en|de)/audimediatv/(?:video/)?([^/?#]+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    display_id(url).is_some()
}

/// The `amtve-<x>-<stage>-<id>-<lang>`-like payload id of the page's embed: (stage mode, video id).
fn payload(html: &str) -> Option<(String, String)> {
    const PATS: &[&str] = &[
        r#"class="amtv-embed"[^>]+id="([0-9a-z-]+)""#,
        r#"id="([0-9a-z-]+)"[^>]+class="amtv-embed""#,
        r#"class=\\"amtv-embed\\"[^>]+id=\\"([0-9a-z-]+)\\""#,
        r#"id=\\"([0-9a-z-]+)\\"[^>]+class=\\"amtv-embed\\""#,
        r#"id=(?:\\)?"(amtve-[a-z]-\d+-[a-z]{2})"#,
    ];
    let raw = PATS.iter().find_map(|p| regex::Regex::new(p).ok()?.captures(html).map(|c| c[1].to_string()))?;
    let parts: Vec<&str> = raw.split('-').collect();
    (parts.len() == 4).then(|| (parts[1].to_string(), parts[2].to_string()))
}

fn media_from(v: &Value, id: &str, url: &str) -> Result<Media> {
    let title = jstr(v, &["title"]).ok_or_else(|| ExtractError::parse("Audi MediaTV: no title"))?;
    let mut formats = Vec::new();
    if let Some(u) = jstr(v, &["stream_url_hls"]) {
        formats.push(Format::hls("hls", &u));
    }
    static BR: OnceLock<regex::Regex> = OnceLock::new();
    for (i, vv) in v["video_versions"].as_array().into_iter().flatten().enumerate() {
        let Some(u) = jstr(vv, &["download_url"]).or_else(|| jstr(vv, &["stream_url"])) else { continue };
        let id = re(&BR, r"(\d+)k").captures(&u).map(|c| format!("http-{}", &c[1])).unwrap_or_else(|| format!("http-{i}"));
        let mut f = Format::http(&id, &u, "mp4");
        f.width = jnum(vv, &["width"]).map(|n| n as u32);
        f.height = jnum(vv, &["height"]).map(|n| n as u32);
        f.abr = jnum(vv, &["audio_bitrate"]);
        f.tbr = jnum(vv, &["video_bitrate"]).map(|vb| vb + f.abr.unwrap_or(0.0));
        formats.push(f);
    }
    let ts = jstr(v, &["publication_date"]).and_then(|d| unix_from_iso(&d));
    Ok(Media {
        id: id.to_string(),
        title,
        extractor: "AudiMedia".into(),
        webpage_url: url.to_string(),
        description: jstr(v, &["subtitle"]),
        thumbnail: jstr(v, &["thumbnail_image", "file"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jnum(v, &["duration"]),
        view_count: jnum(v, &["view_count"]).map(|n| n as u64),
        formats,
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (_, html) = http.get_text(url, &[]).await.map_err(|e| {
        if e.code == "NOT_FOUND" { ExtractError::unavailable("Audi MediaTV: this video page is gone (the media center moved to audi.com)") } else { e }
    })?;
    let (stage, id) = payload(&html).ok_or_else(|| ExtractError::unavailable("Audi MediaTV: no video embed on this page"))?;
    if stage == "s" || stage == "e" {
        return Err(ExtractError::new("NOT_LIVE", "Audi MediaTV: live streams and ended live streams are not supported"));
    }
    let api = format!("https://www.audimedia.tv/api/video/v1/videos/{id}?embed%5B%5D=video_versions&embed%5B%5D=thumbnail_image");
    let v = http.get_json(&api, &[]).await?;
    Ok(Extracted::Video(media_from(&v["results"], &id, url)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links_and_payload() {
        assert!(matches("https://www.audi-mediacenter.com/en/audimediatv/60-seconds-of-audi-sport-104-2015-wec-bahrain-rookie-test-1467"));
        assert!(matches("https://www.audi-mediacenter.com/en/audimediatv/video/60-seconds-of-audi-sport-104-2015-wec-bahrain-rookie-test-2991"));
        assert!(!matches("https://www.audi-mediacenter.com/en/press-releases"));
        let html = r#"<div class="amtv-embed" id="amtve-a-v-1565-en"></div>"#;
        assert_eq!(payload(html), Some(("v".into(), "1565".into())));
        let html = r#"x = "<div id=\"amtve-a-s-77-de\" class=\"amtv-embed\">""#;
        assert_eq!(payload(html), Some(("s".into(), "77".into())));
    }

    #[test]
    fn api_answer() {
        let v = json!({"title": "60 Seconds", "subtitle": "d", "publication_date": "2015-11-24T08:49:00+00:00", "duration": 74022,
            "stream_url_hls": "https://x/master.m3u8",
            "video_versions": [{"download_url": "https://x/v_1500k.mp4", "width": 1280, "height": 720, "audio_bitrate": 128, "video_bitrate": 1372}]});
        let m = media_from(&v, "1565", "u").unwrap();
        assert_eq!(m.title, "60 Seconds");
        assert_eq!(m.timestamp, Some(1448354940));
        assert_eq!(m.formats.len(), 2);
        assert_eq!(m.formats[1].format_id, "http-1500");
        assert_eq!(m.formats[1].height, Some(720));
    }
}
