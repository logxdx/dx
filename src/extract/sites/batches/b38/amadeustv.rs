//! Amadeus TV (yt-dlp's AmadeusTV, `amadeus.tv/library/<hex id>`): the page's Nuxt payload names the Tencent Cloud
//! VOD file id; `playvideo.qcloud.com/getplayinfo/v2/1253584441/<file id>` lists the source file and its transcodes
//! (MP4 links, played with the site as Referer).

use super::common::{json, page, re};
use super::js::nuxt_payload;
use crate::extract::util::{date_from_unix, jnum, jstr, ju64, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;
use std::sync::OnceLock;

const SITE: &str = "Amadeus TV";
const REFERER: &str = "http://www.amadeus.tv/";

fn display_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    Some(re(&RE, r"^https?://(?:www\.)?amadeus\.tv/library/([\da-f]+)").captures(url)?[1].to_string())
}

pub fn matches(url: &str) -> bool {
    display_id(url).is_some()
}

/// The MP4 renditions of a `getplayinfo` answer: the source video, then each transcode.
fn formats(info: &Value) -> Vec<Format> {
    let vi = &info["videoInfo"];
    let mut list: Vec<&Value> = Vec::new();
    if vi["sourceVideo"].is_object() {
        list.push(&vi["sourceVideo"]);
    }
    list.extend(vi["transcodeList"].as_array().into_iter().flatten().filter(|v| v.is_object()));
    list.into_iter()
        .filter_map(|v| {
            let u = jstr(v, &["url"]).filter(|u| u.starts_with("http"))?;
            let def = v["definition"].as_u64().unwrap_or(0);
            let ext = crate::extract::util::url_ext(&u).unwrap_or_else(|| "mp4".into());
            let mut f = if u.contains(".m3u8") { Format::hls(&format!("hls-{def}"), &u) } else { Format::http(&format!("http-{def}"), &u, &ext) };
            f.width = ju64(v, &["width"]).filter(|n| *n > 0).map(|n| n as u32);
            f.height = ju64(v, &["height"]).filter(|n| *n > 0).map(|n| n as u32);
            f.filesize = ju64(v, &["totalSize"]).or_else(|| ju64(v, &["size"])).filter(|n| *n > 0);
            f.vcodec = jstr(v, &["videoStreamList", "0", "codec"]);
            f.acodec = jstr(v, &["audioStreamList", "0", "codec"]);
            f.fps = jnum(v, &["videoStreamList", "0", "fps"]).filter(|n| *n > 0.0);
            Some(f.header("Referer", REFERER))
        })
        .collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let display = display_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = page(http, url, SITE).await?;
    let nuxt = nuxt_payload(&html, "__NUXT__").ok_or_else(|| ExtractError::parse(format!("{SITE}: no Nuxt data on the page")))?;
    let item = &nuxt["fetch"]["0"]["item"];
    let item = if item.is_object() { item } else { &nuxt["fetch"][0]["item"] };
    let video_id = jstr(item, &["video"]).ok_or_else(|| ExtractError::parse(format!("{SITE}: unable to find the video id")))?;
    let info = json(http, &format!("http://playvideo.qcloud.com/getplayinfo/v2/1253584441/{video_id}"), SITE, &[("Referer", REFERER)]).await?;
    if info["code"].as_i64().is_some_and(|c| c != 0) {
        let msg = jstr(&info, &["message"]).unwrap_or_default();
        return Err(ExtractError::unavailable(format!("{SITE}: the video service answered: {msg}")));
    }
    let formats = formats(&info);
    if formats.is_empty() {
        return Err(ExtractError::unavailable(format!("{SITE}: no playable file")));
    }
    let pick = |keys: &[&str]| keys.iter().find_map(|k| jstr(item, &[k]).filter(|s| !s.is_empty()));
    let ts = jstr(item, &["date"]).and_then(|d| unix_from_iso(&d));
    Ok(Extracted::Video(Media {
        id: video_id.clone(),
        title: pick(&["title", "title_en", "title_cn"]).or_else(|| jstr(&info, &["videoInfo", "basicInfo", "name"])).unwrap_or(display),
        extractor: "AmadeusTV".into(),
        webpage_url: url.to_string(),
        description: pick(&["description", "description_en", "description_cn"]),
        thumbnail: jstr(&info, &["coverInfo", "coverUrl"]),
        duration: jnum(&info, &["videoInfo", "sourceVideo", "floatDuration"]).or_else(|| jnum(&info, &["videoInfo", "sourceVideo", "duration"])),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        view_count: ju64(item, &["view"]),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_playinfo() {
        assert_eq!(display_id("http://www.amadeus.tv/library/65091a87ff85af59d9fc54c3").as_deref(), Some("65091a87ff85af59d9fc54c3"));
        assert_eq!(display_id("https://amadeus.tv/library/65091a87ff85af59d9fc54c3?x=1").as_deref(), Some("65091a87ff85af59d9fc54c3"));
        assert!(!matches("https://amadeus.tv/news/1"));
        let info = serde_json::json!({"videoInfo":{"sourceVideo":{"url":"http://1253584441.vod2.myqcloud.com/a/b/f0.mp4","definition":0,"width":1920,"height":1080,"size":123,"floatDuration":1264.8,
            "videoStreamList":[{"codec":"h264","fps":25}],"audioStreamList":[{"codec":"aac"}]},
            "transcodeList":[{"url":"http://1253584441.vod2.myqcloud.com/a/b/v.f30.mp4","definition":30,"width":1280,"height":720,"totalSize":99}]}});
        let f = formats(&info);
        assert_eq!(f.len(), 2);
        assert_eq!((f[0].format_id.as_str(), f[0].height, f[0].filesize, f[0].fps), ("http-0", Some(1080), Some(123), Some(25.0)));
        assert_eq!((f[1].format_id.as_str(), f[1].filesize), ("http-30", Some(99)));
        assert_eq!(f[1].http_headers.get("Referer").map(String::as_str), Some(REFERER));
    }
}
