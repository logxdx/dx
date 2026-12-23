//! Perform Group's ePlayer (`player.performgroup.com/eplayer[/eplayer.html|.js]#<player id>.<auth token>`): the
//! feed's bootstrap names the video, its VOD answer the HLS manifest and MP4 files.

use super::common::{get_status, re, set_time};
use crate::extract::util::{jnum, jstr};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;
use std::sync::OnceLock;

fn parts(url: &str) -> Option<(String, String)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://player\.performgroup\.com/eplayer(?:/eplayer\.html|\.js)#/?([0-9a-f]{26})\.([0-9a-z]{26})")
        .captures(url)
        .map(|c| (c[1].to_string(), c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    parts(url).is_some()
}

async fn call(http: &Http, service: &str, token: &str, id: &str, referer: &str) -> Result<Value> {
    let u = format!("http://ep3.performfeeds.com/ep{service}/{token}/{id}/?_fmt=json");
    let (status, _, body) = get_status(http, &u, &[("Referer", referer), ("Origin", "http://player.performgroup.com")]).await?;
    match serde_json::from_str(&body) {
        Ok(v) if status < 400 => Ok(v),
        _ if status == 400 || status == 404 => Err(ExtractError::unavailable(format!("Perform Group: the feed answered {status} (player gone)"))),
        _ => Err(ExtractError::new("HTTP_STATUS", format!("Perform Group: the feed answered {status}"))),
    }
}

/// The formats of a VOD `media` object.
fn formats(media: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    if let Some(h) = jstr(media, &["hls", "url"]) {
        out.push(Format::hls("hls", &h));
    }
    for c in media["content"].as_array().into_iter().flatten() {
        let Some(u) = jstr(c, &["url"]) else { continue };
        let tbr = jnum(c, &["bitrate"]).map(|b| b / 1000.0);
        let id = tbr.map(|t| format!("http-{}", t as u64)).unwrap_or_else(|| "http".into());
        let mut f = Format::http(&id, &u, "mp4");
        f.tbr = tbr;
        f.width = jnum(c, &["width"]).map(|w| w as u32);
        f.height = jnum(c, &["height"]).map(|h| h as u32);
        f.filesize = jnum(c, &["fileSize"]).map(|s| s as u64);
        f.fps = jnum(c, &["videoFrameRate"]);
        out.push(f);
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (player, token) = parts(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let boot = call(http, "bootstrap", &token, &player, url).await?;
    let video = &boot["config"]["dataSource"]["sourceItems"][0]["videos"][0];
    let id = jstr(video, &["uuid"]).ok_or_else(|| ExtractError::unavailable("Perform Group: no video in this player"))?;
    let vod = call(http, "vod", &token, &id, url).await?;
    let formats = formats(&vod["videos"]["video"][0]["media"]);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Perform Group: no stream for this video"));
    }
    let mut m = Media {
        title: jstr(video, &["title"]).unwrap_or_else(|| id.clone()),
        id,
        extractor: "PerformGroup".into(),
        webpage_url: url.to_string(),
        description: jstr(video, &["description"]),
        thumbnail: jstr(video, &["poster"]),
        duration: jnum(video, &["duration"]),
        formats,
        ..Default::default()
    };
    set_time(&mut m, jnum(video, &["publishedTime"]).map(|t| (t / 1000.0) as i64));
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links_and_formats() {
        let (p, t) = parts("http://player.performgroup.com/eplayer/eplayer.html#d478c41c5d192f56b9aa859de8.1w4crrej5w14e1ed4s1ce4ykab").unwrap();
        assert_eq!(p, "d478c41c5d192f56b9aa859de8");
        assert_eq!(t, "1w4crrej5w14e1ed4s1ce4ykab");
        assert!(matches("https://player.performgroup.com/eplayer.js#/d478c41c5d192f56b9aa859de8.1w4crrej5w14e1ed4s1ce4ykab"));
        assert!(!matches("http://player.performgroup.com/eplayer/eplayer.html"));
        let f = formats(&json!({"hls":{"url":"https://h/m.m3u8"},"content":[{"url":"https://h/a.mp4","bitrate":1500000,"width":1280,"height":720}]}));
        assert_eq!(f.len(), 2);
        assert_eq!(f[1].format_id, "http-1500");
        assert_eq!(f[1].height, Some(720));
    }
}
