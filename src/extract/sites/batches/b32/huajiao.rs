//! Huajiao 花椒直播 (`huajiao.com/l/<id>`): the page's `var feed = {...}` holds the title, author and HLS link of a
//! live or its replay. A finished live without a replay sends the page to the home page (VIDEO_UNAVAILABLE).

use super::common::re;
use crate::extract::util::{date_from_unix, jstr, json_after_re, meta, parse_duration, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;
use std::sync::OnceLock;

fn live_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?huajiao\.com/l/([0-9]+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    live_id(url).is_some()
}

fn media_from(feed: &Value, id: &str, url: &str, description: Option<String>) -> Result<Media> {
    let f = &feed["feed"];
    let title = jstr(f, &["formated_title"]).ok_or_else(|| ExtractError::parse("Huajiao: no title in the feed"))?;
    let m3u8 = jstr(f, &["m3u8"]).ok_or_else(|| ExtractError::unavailable("Huajiao: this live has no stream"))?;
    let ts = jstr(feed, &["creatime"]).and_then(|t| unix_from_iso(&t));
    Ok(Media {
        id: id.to_string(),
        title,
        extractor: "Huajiao".into(),
        webpage_url: url.to_string(),
        description,
        duration: jstr(f, &["duration"]).and_then(|d| parse_duration(&d)),
        thumbnail: jstr(f, &["image"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        uploader: jstr(&feed["author"], &["nickname"]),
        uploader_id: jstr(&feed["author"], &["uid"]),
        formats: vec![Format::hls("hls", &m3u8)],
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = live_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (final_url, html) = http.get_text(url, &[]).await?;
    static FEED: OnceLock<regex::Regex> = OnceLock::new();
    let feed = json_after_re(&html, re(&FEED, r"var\s+feed\s*="));
    let Some(feed) = feed else {
        if live_id(&final_url).is_none() {
            return Err(ExtractError::unavailable("Huajiao: this live is over (the page sends to the home page)"));
        }
        return Err(ExtractError::parse("Huajiao: no feed data on the page"));
    };
    Ok(Extracted::Video(media_from(&feed, &id, url, meta(&html, &["description"]))?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links_and_feed() {
        assert_eq!(live_id("http://www.huajiao.com/l/38941232").as_deref(), Some("38941232"));
        assert!(!matches("https://www.huajiao.com/"));
        let feed = json!({"feed": {"formated_title": "#新人求关注#", "m3u8": "https://x/a.m3u8", "duration": "00:40:24"},
            "creatime": "2016-10-07 19:20:59", "author": {"nickname": "Penny_余姿昀", "uid": "75206005"}});
        let m = media_from(&feed, "38941232", "u", None).unwrap();
        assert_eq!(m.duration, Some(2424.0));
        assert_eq!(m.uploader_id.as_deref(), Some("75206005"));
        assert_eq!(m.upload_date.as_deref(), Some("20161007"));
    }
}
