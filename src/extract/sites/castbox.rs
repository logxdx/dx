//! Castbox: episodes (`castbox.fm/episode/<title>-id<channel>-id<episode>`) through the public `everest.castbox.fm`
//! episode API, and channels (`castbox.fm/channel/<title>-id<channel>`) as the RSS feed their page names.

use crate::extract::util::{date_from_unix, host, jnum, jstr, ju64, path_parts, unix_from_iso, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

pub fn matches(url: &str) -> bool {
    host(url) == "castbox.fm" && ids(url).is_some()
}

/// ("episode" | "channel", channel id, episode id).
fn ids(url: &str) -> Option<(&'static str, String, Option<String>)> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"id(\d+)").unwrap());
    let p = path_parts(url);
    let seg = p.get(1)?;
    let nums: Vec<String> = re.captures_iter(seg).map(|c| c[1].to_string()).collect();
    match p.first()?.as_str() {
        "episode" if nums.len() >= 2 => Some(("episode", nums[nums.len() - 2].clone(), Some(nums[nums.len() - 1].clone()))),
        "channel" if !nums.is_empty() => Some(("channel", nums[nums.len() - 1].clone(), None)),
        _ => None,
    }
}

fn percent_decode(s: &str) -> String {
    url::form_urlencoded::parse(format!("x={}", s.replace('+', "%2B")).as_bytes()).next().map(|(_, v)| v.into_owned()).unwrap_or_default()
}

/// The page's `window.__INITIAL_STATE__` (a URL-encoded JSON string, or plain JSON).
fn initial_state(html: &str) -> Option<Value> {
    let at = html.find("window.__INITIAL_STATE__")?;
    let rest = &html[at..];
    let eq = rest.find('=')? + 1;
    let v = serde_json::Deserializer::from_str(rest[eq..].trim_start()).into_iter::<Value>().next()?.ok()?;
    match v {
        Value::String(s) => serde_json::from_str(&percent_decode(&s)).ok(),
        v => Some(v),
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (kind, cid, eid) = ids(url).ok_or_else(|| ExtractError::unsupported(url))?;
    if kind == "channel" {
        let (_, html) = http.get_text(&format!("https://castbox.fm/channel/id{cid}"), &[]).await?;
        let st = initial_state(&html).ok_or_else(|| ExtractError::parse("Castbox: no channel data in the page"))?;
        let info = &st["ch"]["chInfo"];
        let feed_url = jstr(info, &["rss_url"]).ok_or_else(|| ExtractError::unavailable("Castbox: this channel names no feed"))?;
        let feed = super::feed::fetch(http, &feed_url).await?;
        let mut pl = super::feed::playlist(&feed_url, &feed, "castbox:channel");
        pl.id = cid;
        pl.webpage_url = url.to_string();
        if let Some(t) = jstr(info, &["title"]) {
            pl.title = t;
        }
        return Ok(Extracted::Playlist(pl));
    }
    let eid = eid.unwrap_or_default();
    let d = http.get_json(&format!("https://everest.castbox.fm/data/episode/v4?eid={eid}"), &[]).await?;
    let e = &d["data"];
    let link = jstr(e, &["url"]).or_else(|| e["urls"].as_array().and_then(|a| a.first()).and_then(Value::as_str).map(str::to_string));
    let link = link.ok_or_else(|| ExtractError::unavailable("Castbox: no audio for this episode"))?;
    let video = e["video"].as_i64() == Some(1) || jstr(e, &["video"]).as_deref() == Some("1");
    let ext = url_ext(&link).filter(|x| matches!(x.as_str(), "mp3" | "m4a" | "aac" | "mp4" | "m4v" | "ogg" | "opus")).unwrap_or_else(|| if video { "mp4".into() } else { "mp3".into() });
    let mut f = Format::http(&ext, &link, &ext);
    if !video && !matches!(ext.as_str(), "mp4" | "m4v") {
        f = f.audio_only(match ext.as_str() {
            "m4a" | "aac" => "aac",
            "ogg" => "vorbis",
            e => e,
        });
    }
    f.filesize_approx = ju64(e, &["size"]).filter(|s| *s > 10_000);
    let ts = jstr(e, &["release_date"]).and_then(|t| unix_from_iso(&t));
    Ok(Extracted::Video(Media {
        id: eid,
        title: jstr(e, &["title"]).unwrap_or_else(|| "episode".into()),
        extractor: "castbox".into(),
        webpage_url: url.to_string(),
        description: jstr(e, &["description"]).map(|d| super::feed::clean_html(&d)),
        duration: jnum(e, &["duration"]).map(|ms| ms / 1000.0),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        uploader: jstr(e, &["author"]).or_else(|| jstr(e, &["channel", "author"])),
        channel: jstr(e, &["channel", "title"]),
        channel_id: Some(cid),
        view_count: ju64(e, &["play_count"]),
        like_count: ju64(e, &["like_count"]),
        age_limit: e["itunes_explicit"].as_bool().map(|x| if x { 18 } else { 0 }),
        thumbnail: jstr(e, &["big_cover_url"]).or_else(|| jstr(e, &["cover_url"])),
        formats: vec![f],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_state() {
        assert_eq!(ids("https://castbox.fm/episode/2599---Lucy-Biggers-id6035361-id1037077684"), Some(("episode", "6035361".into(), Some("1037077684".into()))));
        assert_eq!(ids("https://castbox.fm/channel/The-Joe-Rogan-Experience-id6035361"), Some(("channel", "6035361".into(), None)));
        assert_eq!(ids("https://castbox.fm/channel/id6035361?country=us"), Some(("channel", "6035361".into(), None)));
        assert!(!matches("https://castbox.fm/categories"));
        let html = r#"<script>window.__INITIAL_STATE__ = "%7B%22ch%22%3A%7B%22chInfo%22%3A%7B%22rss_url%22%3A%22https%3A%2F%2Ff.example%2Frss%22%2C%22title%22%3A%22A%2BB%20C%22%7D%7D%7D";</script>"#;
        let st = initial_state(html).unwrap();
        assert_eq!(st["ch"]["chInfo"]["rss_url"], "https://f.example/rss");
        assert_eq!(st["ch"]["chInfo"]["title"], "A+B C");
    }
}
