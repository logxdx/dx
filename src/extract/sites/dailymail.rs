//! Daily Mail video pages and embeds (`dailymail.co.uk/video/<channel>/video-<id>/<slug>.html`,
//! `dailymail.co.uk/embed/video/<id>.html`, the same on dailymail.com): the player options in the page name the
//! video's sources list, which has the MP4 renditions and HLS playlists.

use crate::extract::util::{host, html_unescape, jnum, jstr, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Protocol, Result, Thumbnail};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

fn video_id(url: &str) -> Option<String> {
    if !matches!(host(url).as_str(), "dailymail.co.uk" | "dailymail.com") {
        return None;
    }
    let p = path_parts(url);
    let num = |s: &str| (!s.is_empty() && s.chars().all(|c| c.is_ascii_digit())).then(|| s.to_string());
    match p.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["video", _, v, ..] => v.strip_prefix("video-").and_then(num),
        ["embed", "video", f, ..] => num(f.trim_end_matches(".html")),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// The page player's options (`data-opts='{...}'`).
fn player_opts(html: &str) -> Option<Value> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"data-opts='(\{.+?\})'"#).unwrap());
    re.captures_iter(html).find_map(|c| serde_json::from_str(&html_unescape(&c[1])).ok())
}

fn formats_from(sources: &Value) -> Vec<Format> {
    let body = sources.get("body").filter(|b| b.is_object()).unwrap_or(sources);
    let mut out: Vec<Format> = Vec::new();
    for r in body["renditions"].as_array().into_iter().flatten() {
        let Some(u) = jstr(r, &["url"]).filter(|u| u.starts_with("http")) else { continue };
        if out.iter().any(|f| f.url == u) {
            continue;
        }
        let tbr = jnum(r, &["encodingRate"]).map(|b| (b / 1000.0).round()).filter(|b| *b > 0.0);
        let (w, h) = (jnum(r, &["frameWidth"]).map(|x| x as u32), jnum(r, &["frameHeight"]).map(|x| x as u32));
        let hls = jstr(r, &["videoContainer"]).as_deref() == Some("M2TS") || u.contains(".m3u8");
        let id = format!("{}-{}", if hls { "hls" } else { "mp4" }, tbr.unwrap_or(0.0) as u64);
        // Each HLS rendition is one media playlist (no master), so it is a plain format of its own.
        let mut f = if hls { Format::hls(&id, &u) } else { Format::http(&id, &u, "mp4") };
        f.tbr = tbr;
        f.width = w;
        f.height = h;
        f.vcodec = jstr(r, &["videoCodec"]).map(|c| if c == "H264" { "avc1".to_string() } else { c.to_ascii_lowercase() });
        out.push(f);
    }
    // The HLS renditions are the same encodes as the MP4 files, one media playlist each (no ladder): offered only
    // when there is no MP4.
    if out.iter().any(|f| f.protocol == Protocol::Https) {
        out.retain(|f| f.protocol == Protocol::Https);
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page_url, html) = http.get_text(url, &[]).await?;
    let opts = player_opts(&html).ok_or_else(|| ExtractError::unavailable("Daily Mail: no video player on this page"))?;
    let sources_url = jstr(&opts, &["plugins", "sources", "url"])
        .or_else(|| jstr(&opts, &["sources", "url"]))
        .unwrap_or_else(|| format!("https://www.dailymail.co.uk/api/player/{id}/video-sources.json"));
    let mut formats = match http.get_json(&sources_url, &[]).await {
        Ok(s) => formats_from(&s),
        Err(_) => Vec::new(),
    };
    if formats.is_empty() {
        // The sources list failed: the player's own MP4.
        if let Some(src) = jstr(&opts, &["src"]).filter(|s| s.starts_with("http")) {
            formats.push(Format::http("mp4", &src, "mp4"));
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Daily Mail: no playable source for this video"));
    }
    let thumb = jstr(&opts, &["poster"]).or_else(|| jstr(&opts, &["thumbnail"]));
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(&opts, &["title"]).map(|t| html_unescape(&t)).unwrap_or(id),
        extractor: "dailymail".into(),
        webpage_url: jstr(&opts, &["linkBaseURL"]).unwrap_or(page_url),
        description: jstr(&opts, &["descr"]).map(|d| html_unescape(&d)),
        uploader: jstr(&opts, &["source"]),
        duration: jnum(&opts, &["duration"]).map(|d| d / 1000.0).filter(|d| *d > 0.0),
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
    fn ids_opts_and_renditions() {
        assert_eq!(video_id("https://www.dailymail.co.uk/video/news/video-3760727/Mystery-object.html").as_deref(), Some("3760727"));
        assert_eq!(video_id("https://www.dailymail.com/embed/video/3760727.html").as_deref(), Some("3760727"));
        assert_eq!(video_id("https://www.dailymail.co.uk/news/article-1/x.html"), None);
        let html = r#"<div data-opts='{"title":"Mystery &amp; object","duration":30000,"plugins":{"sources":{"url":"https://www.dailymail.com/api/player/43/video-sources.json"}}}'>"#;
        let o = player_opts(html).unwrap();
        assert_eq!(jstr(&o, &["title"]).as_deref(), Some("Mystery & object"));
        let s = serde_json::json!({"renditions": [
            {"url": "https://v/480x270_M2TS_1.m3u8", "frameWidth": 270, "frameHeight": 480, "videoContainer": "M2TS", "encodingRate": 372736, "videoCodec": "H264"},
            {"url": "https://v/1024x576_MP4_1.mp4", "frameWidth": 576, "frameHeight": 1024, "videoContainer": "MP4", "encodingRate": 1327104}]});
        let f = formats_from(&s);
        assert_eq!(f.iter().map(|f| f.format_id.as_str()).collect::<Vec<_>>(), vec!["mp4-1327"]);
        assert_eq!(formats_from(&serde_json::json!({"renditions": [s["renditions"][0].clone()]}))[0].format_id, "hls-373");
    }
}
