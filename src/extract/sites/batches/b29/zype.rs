//! Zype player embeds (`player.zype.com/embed/<id>.js|json|html?api_key=...`, or with `app_key`, `player_key` or
//! `access_token`), yt-dlp's `ZypeIE`: the player's JSON answer holds either the outputs (HLS, MP4, M4A, MP3) or the
//! player script with its HLS manifest (or a Verizon Media / Uplynk asset), the text tracks and the video's metadata.
//! A refusal for a subscriber-only video answers LOGIN_REQUIRED.

use super::common::re;
use crate::extract::util::{date_from_unix, jnum, jstr, unix_from_iso, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle, Thumbnail};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

fn video_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://player\.zype\.com/embed/([\da-fA-F]+)\.(?:js|json|html)\?.*?(?:access_token|(?:ap[ip]|player)_key)=[^&]+")
        .captures(url)
        .map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// The player's JSON link for an embed link (`.js?` / `.html?` -> `.json?`).
fn json_url(url: &str) -> String {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"\.(?:js|html)\?").replace(url.split('#').next().unwrap_or(url), ".json?").into_owned()
}

/// The `key: '<value>'` of a JavaScript object literal.
fn js_attr(src: &str, key: &str) -> Option<String> {
    regex::Regex::new(&format!(r#"\b{key}\s*:\s*['"]([^'"]+)['"]"#)).ok()?.captures(src).map(|c| c[1].to_string())
}

fn parse(v: &Value, id: &str, url: &str) -> Result<Media> {
    let resp = &v["response"];
    let video = &resp["video"];
    let mut formats = Vec::new();
    let mut tracks: Vec<Value> = Vec::new();
    if let Some(body) = resp["body"].as_object() {
        for o in body.get("outputs").and_then(Value::as_array).into_iter().flatten() {
            let Some(u) = jstr(o, &["url"]) else { continue };
            let name = jstr(o, &["name"]).unwrap_or_default();
            if name == "m3u8" {
                formats.push(Format::hls("hls", &u));
                continue;
            }
            let audio = matches!(name.as_str(), "m4a" | "mp3");
            let ext = if audio { name.clone() } else { url_ext(&u).unwrap_or_else(|| "mp4".into()) };
            let mut f = Format::http(if name.is_empty() { &ext } else { &name }, &u, &ext);
            f.tbr = jnum(o, &["bitrate"]);
            if audio {
                f = f.audio_only(if name == "m4a" { "aac" } else { "mp3" });
                f.abr = f.tbr;
            } else {
                f.height = jnum(o, &["height"]).map(|h| h as u32);
                f.width = jnum(o, &["width"]).map(|w| w as u32);
            }
            formats.push(f);
        }
        tracks = body.get("subtitles").and_then(Value::as_array).cloned().unwrap_or_default();
    } else if let Some(body) = resp["body"].as_str() {
        static M3U8: OnceLock<regex::Regex> = OnceLock::new();
        static SOURCE: OnceLock<regex::Regex> = OnceLock::new();
        static TRACKS: OnceLock<regex::Regex> = OnceLock::new();
        let mut m3u8 = re(&M3U8, r#"["']([^"']+\.m3u8[^"']*)["']"#).captures(body).map(|c| c[1].replace("\\/", "/"));
        if m3u8.is_none() {
            if let Some(src) = re(&SOURCE, r"(?s)sources\s*:\s*\[\s*(\{.+?\})\s*\]").captures(body) {
                if js_attr(&src[1], "integration").as_deref() == Some("verizon-media") {
                    m3u8 = js_attr(&src[1], "id").map(|a| format!("https://content.uplynk.com/{a}.m3u8"));
                }
            }
        }
        if let Some(m) = m3u8 {
            formats.push(Format::hls("hls", &m));
        }
        if let Some(c) = re(&TRACKS, r"textTracks\s*:\s*(\[[^\]]+\])").captures(body) {
            tracks = serde_json::from_str::<Vec<Value>>(&c[1]).unwrap_or_default();
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Zype: the player has no stream for this video"));
    }
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for t in &tracks {
        let Some(u) = jstr(t, &["file"]).or_else(|| jstr(t, &["src"])) else { continue };
        let lang = jstr(t, &["label"]).unwrap_or_else(|| "English".into());
        let ext = url_ext(&u).unwrap_or_else(|| "vtt".into());
        subtitles.entry(lang).or_default().push(Subtitle { url: u, ext, name: None });
    }
    let thumbnails: Vec<Thumbnail> = video["thumbnails"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| Some(Thumbnail { url: jstr(t, &["url"])?, width: jnum(t, &["width"]).map(|w| w as u32), height: jnum(t, &["height"]).map(|h| h as u32) }))
        .collect();
    let ts = jstr(video, &["published_at"]).and_then(|t| unix_from_iso(&t));
    Ok(Media {
        id: id.to_string(),
        title: jstr(video, &["title"]).unwrap_or_else(|| id.to_string()),
        extractor: "Zype".into(),
        webpage_url: url.to_string(),
        description: ["description", "ott_description", "short_description"].iter().find_map(|k| jstr(video, &[k])),
        duration: jnum(video, &["duration"]),
        view_count: jnum(video, &["request_count"]).map(|n| n as u64),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnail: thumbnails.iter().max_by_key(|t| t.width.unwrap_or(0)).map(|t| t.url.clone()),
        thumbnails,
        formats,
        subtitles,
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (status, v) = http.get_json_status(&json_url(url), &[]).await?;
    if status >= 400 {
        let msg = jstr(&v, &["message"]).unwrap_or_else(|| format!("the player answered {status}"));
        let low = msg.to_ascii_lowercase();
        return Err(if matches!(status, 401 | 403) || low.contains("subscri") || low.contains("entitle") {
            ExtractError::login(format!("Zype: {msg}"))
        } else if status == 404 {
            ExtractError::unavailable(format!("Zype: {msg}"))
        } else {
            ExtractError::new("HTTP_STATUS", format!("Zype: {msg}"))
        });
    }
    Ok(Extracted::Video(parse(&v, &id, url)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        let u = "https://player.zype.com/embed/5b400b834b32992a310622b9.js?api_key=jZ9GUhR&autoplay=false&controls=true";
        assert_eq!(video_id(u).as_deref(), Some("5b400b834b32992a310622b9"));
        assert_eq!(json_url(u), "https://player.zype.com/embed/5b400b834b32992a310622b9.json?api_key=jZ9GUhR&autoplay=false&controls=true");
        assert!(matches("https://player.zype.com/embed/5b400b834b32992a310622b9.html?access_token=abc"));
        assert!(matches("https://player.zype.com/embed/5b400b8.json?autoplay=1&app_key=k"));
        assert!(!matches("https://player.zype.com/embed/5b400b834b32992a310622b9.js"));
    }

    #[test]
    fn answers() {
        let v = serde_json::json!({"response": {"body": {"outputs": [
            {"name": "m3u8", "url": "https://z/a.m3u8"},
            {"name": "mp4", "url": "https://z/a.mp4", "bitrate": 2000, "height": 720, "width": 1280},
            {"name": "m4a", "url": "https://z/a.m4a", "bitrate": 128}], "subtitles": [{"file": "https://z/en.vtt", "label": "English"}]},
            "video": {"title": "Smoky Barbecue Favorites", "published_at": "2017-09-09T00:00:00.000Z", "duration": 1500}}});
        let m = parse(&v, "5b4", "https://u").unwrap();
        assert_eq!(m.title, "Smoky Barbecue Favorites");
        assert_eq!(m.formats.len(), 3);
        assert_eq!(m.formats[2].acodec.as_deref(), Some("aac"));
        assert_eq!(m.upload_date.as_deref(), Some("20170909"));
        assert_eq!(m.timestamp, Some(1504915200));
        let s = serde_json::json!({"response": {"body": "var p = {sources: [{integration: 'verizon-media', id: 'abc123'}], textTracks: [{\"src\": \"https://z/t.vtt\"}]};", "video": {"title": "T"}}});
        let m = parse(&s, "x", "https://u").unwrap();
        assert_eq!(m.formats[0].url, "https://content.uplynk.com/abc123.m3u8");
        assert_eq!(m.subtitles["English"][0].url, "https://z/t.vtt");
    }
}
