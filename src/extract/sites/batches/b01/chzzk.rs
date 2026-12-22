//! CHZZK, Naver's live streaming site (`chzzk.naver.com/live/<channel>`, `chzzk.naver.com/video/<n>`), through the
//! site's own service API as yt-dlp's CHZZK extractors: a live channel's HLS playlists, a replay's or upload's DASH
//! manifest from Naver's VOD player (or the rewind HLS playlist of a fresh replay).

use crate::extract::util::{date_from_unix, host, html_unescape, jnum, jstr, path_parts, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

enum Kind {
    Live(String),
    Video(String),
}

fn kind(url: &str) -> Option<Kind> {
    if host(url) != "chzzk.naver.com" {
        return None;
    }
    let p = path_parts(url);
    match (p.first().map(String::as_str), p.get(1)) {
        (Some("live"), Some(id)) if !id.is_empty() && id.bytes().all(|b| b.is_ascii_hexdigit()) => Some(Kind::Live(id.clone())),
        (Some("video"), Some(id)) if !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) => Some(Kind::Video(id.clone())),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

async fn api(http: &Http, path: &str) -> Result<Value> {
    let (status, d) = http
        .get_json_status(&format!("https://api.chzzk.naver.com/service/v3/{path}"), &[("Referer", "https://chzzk.naver.com/")])
        .await?;
    match d.get("content") {
        Some(c) if c.is_object() => Ok(c.clone()),
        _ => {
            let msg = jstr(&d, &["message"]).unwrap_or_else(|| format!("status {status}"));
            Err(if status == 404 || msg.contains("존재하지") {
                ExtractError::new("NOT_FOUND", format!("CHZZK: {msg}"))
            } else if msg.contains("로그인") || jnum(&d, &["code"]) == Some(401.0) {
                ExtractError::login(format!("CHZZK: {msg} (pass --cookies with a chzzk.naver.com session)"))
            } else {
                ExtractError::unavailable(format!("CHZZK: {msg}"))
            })
        }
    }
}

/// The HLS formats of a `livePlaybackJson`/`liveRewindPlaybackJson` string.
fn playback_formats(playback: &str) -> (Vec<Format>, Vec<Thumbnail>) {
    let pb: Value = serde_json::from_str(playback).unwrap_or(Value::Null);
    let mut formats = Vec::new();
    for m in pb["media"].as_array().into_iter().flatten() {
        let Some(path) = jstr(m, &["path"]).filter(|p| p.starts_with("http")) else { continue };
        let ll = jstr(m, &["mediaId"]).as_deref() == Some("LLHLS");
        let mut f = Format::hls(if ll { "hls-ll" } else { "hls" }, &path);
        if ll {
            f.preference = Some(-2);
        }
        formats.push(f);
    }
    let mut thumbs = Vec::new();
    if let Some(t) = jstr(&pb, &["thumbnail", "snapshotThumbnailTemplate"]).filter(|t| t.contains("{type}")) {
        for w in pb["thumbnail"]["types"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            thumbs.push(Thumbnail { url: t.replace("{type}", w), width: w.parse().ok(), height: None });
        }
    }
    (formats, thumbs)
}

/// The whole-file MP4 renditions of the VOD player's manifest (each `Representation` of the `video/mp4` set is one
/// file named by its `BaseURL`).
fn mpd_files(xml: &str) -> Vec<Format> {
    static SET: OnceLock<Regex> = OnceLock::new();
    static REP: OnceLock<Regex> = OnceLock::new();
    static ATTR: OnceLock<Regex> = OnceLock::new();
    let set = SET.get_or_init(|| Regex::new(r#"(?s)<AdaptationSet\b([^>]*)>(.*?)</AdaptationSet>"#).unwrap());
    let rep = REP.get_or_init(|| Regex::new(r#"(?s)<Representation\b([^>]*)>.*?<BaseURL>\s*([^<]+?)\s*</BaseURL>"#).unwrap());
    let attr = ATTR.get_or_init(|| Regex::new(r#"\b(id|bandwidth|width|height|frameRate|codecs)="([^"]*)""#).unwrap());
    let mut out = Vec::new();
    for s in set.captures_iter(xml) {
        if !s[1].contains(r#"mimeType="video/mp4""#) {
            continue;
        }
        for r in rep.captures_iter(&s[2]) {
            let u = html_unescape(&r[2]);
            if !u.starts_with("http") {
                continue;
            }
            let a: std::collections::HashMap<String, String> = attr.captures_iter(&r[1]).map(|c| (c[1].to_string(), c[2].to_string())).collect();
            let mut f = Format::http(a.get("id").map(String::as_str).unwrap_or("mp4"), &u, "mp4");
            f.width = a.get("width").and_then(|x| x.parse().ok());
            f.height = a.get("height").and_then(|x| x.parse().ok());
            f.fps = a.get("frameRate").and_then(|x| x.parse().ok());
            f.tbr = a.get("bandwidth").and_then(|x| x.parse::<f64>().ok()).map(|b| b / 1000.0);
            if let Some(c) = a.get("codecs") {
                let (v, au) = crate::extract::util::split_codecs(c);
                f.vcodec = v;
                f.acodec = au;
            }
            out.push(f);
        }
    }
    out
}

async fn live(http: &Http, id: &str) -> Result<Extracted> {
    let d = api(http, &format!("channels/{id}/live-detail")).await?;
    if jstr(&d, &["status"]).as_deref() == Some("CLOSE") {
        return Err(ExtractError::new("NOT_LIVE", format!("CHZZK: channel {id} is not live now")));
    }
    if d["adult"].as_bool() == Some(true) && d["livePlaybackJson"].is_null() {
        return Err(ExtractError::login("CHZZK: this stream is for verified adults (pass --cookies with a chzzk.naver.com session)"));
    }
    let (formats, thumbs) = playback_formats(&jstr(&d, &["livePlaybackJson"]).unwrap_or_default());
    if formats.is_empty() {
        return Err(ExtractError::unavailable("CHZZK: the live stream has no playlist"));
    }
    let ts = jstr(&d, &["openDate"]).and_then(|t| unix_from_iso(&t.replacen(' ', "T", 1)).map(|t| t - 9 * 3600));
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title: jstr(&d, &["liveTitle"]).unwrap_or_else(|| format!("CHZZK live {id}")),
        extractor: "chzzk:live".into(),
        webpage_url: format!("https://chzzk.naver.com/live/{id}"),
        channel: jstr(&d, &["channel", "channelName"]),
        channel_id: jstr(&d, &["channel", "channelId"]),
        uploader: jstr(&d, &["channel", "channelName"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        view_count: jnum(&d, &["accumulateCount"]).map(|x| x as u64),
        thumbnail: thumbs.last().map(|t| t.url.clone()),
        thumbnails: thumbs,
        is_live: Some(true),
        formats,
        ..Default::default()
    }))
}

async fn video(http: &Http, id: &str) -> Result<Extracted> {
    let d = api(http, &format!("videos/{id}")).await?;
    let status = jstr(&d, &["vodStatus"]).unwrap_or_default();
    let mut formats = Vec::new();
    if status == "ABR_HLS" {
        let (vid, key) = (jstr(&d, &["videoId"]), jstr(&d, &["inKey"]));
        match (vid, key) {
            (Some(v), Some(k)) => {
                let mpd = format!("https://apis.naver.com/neonplayer/vodplay/v1/playback/{v}?key={}", crate::extract::util::enc(&k));
                // Without this the player API answers the manifest as JSON.
                let accept = ("Accept", "application/dash+xml");
                let (_, xml) = http.get_text(&mpd, &[accept]).await?;
                formats = mpd_files(&xml);
                if formats.is_empty() {
                    formats.push(Format::dash("dash", &mpd).header(accept.0, accept.1));
                }
            }
            _ => {
                if d["adult"].as_bool() == Some(true) {
                    return Err(ExtractError::login("CHZZK: this video is for verified adults (pass --cookies with a chzzk.naver.com session)"));
                }
                return Err(ExtractError::unavailable("CHZZK: the video has no playback key"));
            }
        }
    } else if let Some(pb) = jstr(&d, &["liveRewindPlaybackJson"]) {
        formats = playback_formats(&pb).0;
        formats.truncate(1);
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable(format!("CHZZK: video {id} is not playable yet (status {status})")));
    }
    let ts = jnum(&d, &["publishDateAt"]).map(|ms| (ms / 1000.0) as i64);
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title: jstr(&d, &["videoTitle"]).unwrap_or_else(|| format!("CHZZK video {id}")),
        extractor: "chzzk:video".into(),
        webpage_url: format!("https://chzzk.naver.com/video/{id}"),
        channel: jstr(&d, &["channel", "channelName"]),
        channel_id: jstr(&d, &["channel", "channelId"]),
        uploader: jstr(&d, &["channel", "channelName"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jnum(&d, &["duration"]),
        view_count: jnum(&d, &["readCount"]).map(|x| x as u64),
        thumbnail: jstr(&d, &["thumbnailImageUrl"]),
        formats,
        ..Default::default()
    }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Live(id) => live(http, &id).await,
        Kind::Video(id) => video(http, &id).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_playback() {
        assert!(matches!(kind("https://chzzk.naver.com/live/c68b8ef525fb3d2fa146344d84991753"), Some(Kind::Live(_))));
        assert!(matches!(kind("https://chzzk.naver.com/video/1754"), Some(Kind::Video(_))));
        assert!(kind("https://chzzk.naver.com/c68b8ef525fb3d2fa146344d84991753").is_none());
        assert!(kind("https://tv.naver.com/v/1754").is_none());
        let pb = r#"{"media":[{"mediaId":"HLS","path":"https://l/hls.m3u8"},{"mediaId":"LLHLS","path":"https://l/ll.m3u8"}],
            "thumbnail":{"snapshotThumbnailTemplate":"https://t/{type}.jpg","types":["480","1080"]}}"#;
        let (f, t) = playback_formats(pb);
        assert_eq!(f.iter().map(|f| f.format_id.as_str()).collect::<Vec<_>>(), ["hls", "hls-ll"]);
        assert_eq!(t[1].url, "https://t/1080.jpg");
        let mpd = r#"<MPD><Period><AdaptationSet maxWidth="1920" mimeType="video/mp4"><Representation id="PD_720P" bandwidth="3189000" width="1280" height="720" frameRate="60" codecs="avc1.4d4020,mp4a.40.2"><nvod:Label kind="fps">60</nvod:Label><BaseURL>https://v/720.mp4?a=1&amp;b=2</BaseURL></Representation></AdaptationSet><AdaptationSet mimeType="video/mp2t"><Representation id="TS" bandwidth="1"><BaseURL>https://v/a.ts</BaseURL></Representation></AdaptationSet></Period></MPD>"#;
        let f = mpd_files(mpd);
        assert_eq!(f.len(), 1);
        assert_eq!((f[0].format_id.as_str(), f[0].height, f[0].url.as_str()), ("PD_720P", Some(720), "https://v/720.mp4?a=1&b=2"));
        assert_eq!((f[0].vcodec.as_deref(), f[0].acodec.as_deref(), f[0].tbr), (Some("avc1.4d4020"), Some("mp4a.40.2"), Some(3189.0)));
    }
}
