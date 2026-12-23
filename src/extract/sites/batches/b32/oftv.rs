//! OFTV (`of.tv/video/<id>` and today's `of.tv/v/<id>`; creators at `of.tv/creators/<handle>` and `of.tv/c/<handle>`).
//! yt-dlp read a Zype player from the page; the site now embeds its own data (`window.__INITIAL_DATA__`) with an HLS
//! `video_src` and a WebVTT transcript, and creator pages load from `api.of.tv/v0/pages/creators/<handle>`. A page
//! that still embeds a Zype player is handed to dx's Zype extractor.

use super::common::re;
use crate::extract::util::{date_from_unix, jnum, jstr, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle};
use serde_json::Value;
use std::sync::OnceLock;

fn video_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?of\.tv/(?:video|v)/(\w+)").captures(url).map(|c| c[1].to_string())
}

fn creator(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?of\.tv/(?:creators|c)/([a-zA-Z0-9-]+)/?(?:$|[?#])").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some() || creator(url).is_some()
}

/// `window.<name> = JSON.parse('...')`: the single-quoted JavaScript string (`"` escapes) read as JSON.
fn js_parsed(html: &str, name: &str) -> Option<Value> {
    let mark = format!("window.{name} = JSON.parse('");
    let start = html.find(&mark)? + mark.len();
    let b = html.as_bytes();
    let mut i = start;
    while i < b.len() && b[i] != b'\'' {
        i += if b[i] == b'\\' { 2 } else { 1 };
    }
    // The JavaScript string as a JSON string: `\'` unescaped, bare `"` escaped.
    let mut lit = String::from("\"");
    let mut chars = html.get(start..i)?.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some('\'') => lit.push('\''),
                Some(n) => {
                    lit.push('\\');
                    lit.push(n);
                }
                None => {}
            },
            '"' => lit.push_str("\\\""),
            _ => lit.push(c),
        }
    }
    lit.push('"');
    let s: String = serde_json::from_str(&lit).ok()?;
    serde_json::from_str(&s).ok()
}

fn media_from(v: &Value, url: &str) -> Option<Media> {
    let id = jstr(v, &["unique_id"])?;
    let src = jstr(v, &["video_src"])?;
    let ts = jstr(v, &["published_at"]).and_then(|t| unix_from_iso(&t));
    let mut m = Media {
        title: jstr(v, &["title"]).unwrap_or_else(|| id.clone()),
        id,
        extractor: "OfTV".into(),
        webpage_url: url.to_string(),
        description: jstr(v, &["description"]),
        duration: jnum(v, &["duration"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnail: jstr(v, &["thumbnail_url"]),
        uploader: jstr(v, &["creator", "channel_name"]),
        uploader_id: jstr(v, &["creator", "oftv_handle"]),
        channel: jstr(v, &["creator", "channel_name"]),
        formats: vec![Format::hls("hls", &src)],
        ..Default::default()
    };
    if let Some(t) = jstr(v, &["transcript", "vtt", "url"]) {
        m.subtitles.insert("en".into(), vec![Subtitle { url: t, ext: "vtt".into(), name: Some("Transcript".into()) }]);
    }
    Some(m)
}

fn zype_embed(html: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r#"<iframe[^>]+src=["'](https?://player\.zype\.com/embed/[\da-fA-F]+\.(?:js|html)\?[^"']+)"#).captures(html).map(|c| crate::extract::util::html_unescape(&c[1]))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(handle) = creator(url) {
        let v = http.get_json(&format!("https://api.of.tv/v0/pages/creators/{handle}"), &[]).await?;
        let d = &v["data"];
        let entries = d["creator_playlist"]["items"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|i| {
                let id = jstr(i, &["unique_id"])?;
                Some(Entry { url: format!("https://of.tv/v/{id}"), id: Some(id), title: jstr(i, &["title"]), duration: jnum(i, &["duration"]), ..Default::default() })
            })
            .collect();
        return Ok(Extracted::Playlist(Playlist {
            id: handle.clone(),
            title: jstr(d, &["creator", "channel_name"]).unwrap_or(handle),
            extractor: "OfTVPlaylist".into(),
            webpage_url: url.to_string(),
            entries,
            ..Default::default()
        }));
    }
    let (final_url, html) = http.get_text(url, &[]).await?;
    if let Some(z) = zype_embed(&html) {
        return Ok(Extracted::Url { url: z });
    }
    let data = js_parsed(&html, "__INITIAL_DATA__").ok_or_else(|| ExtractError::unavailable("OFTV: no video on this page"))?;
    let m = media_from(&data["video"], &final_url).ok_or_else(|| ExtractError::unavailable("OFTV: this video has no stream"))?;
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_page_data() {
        assert_eq!(video_id("https://of.tv/video/627d7d95b353db0001dadd1a").as_deref(), Some("627d7d95b353db0001dadd1a"));
        assert_eq!(video_id("https://of.tv/v/zjtc6").as_deref(), Some("zjtc6"));
        assert_eq!(creator("https://of.tv/creators/this-is-fire/").as_deref(), Some("this-is-fire"));
        assert_eq!(creator("https://of.tv/c/this-is-fire").as_deref(), Some("this-is-fire"));
        assert!(!matches("https://of.tv/creators/this-is-fire/links"));
        let html = r#"<script>window.__INITIAL_DATA__ = JSON.parse('{"video":{"unique_id":"zjtc6","title":"S1E1: Monte Cristo","video_src":"https:\/\/media.of.tv\/videos\/zjtc6\/stream.m3u8?1","duration":"1423","published_at":"2022-05-12T22:35:00.000000Z","creator":{"channel_name":"This is Fire"},"description":"It\'s on"}}');</script>"#;
        let d = js_parsed(html, "__INITIAL_DATA__").unwrap();
        let m = media_from(&d["video"], "u").unwrap();
        assert_eq!(m.title, "S1E1: Monte Cristo");
        assert_eq!(m.formats[0].url, "https://media.of.tv/videos/zjtc6/stream.m3u8?1");
        assert_eq!(m.duration, Some(1423.0));
        assert_eq!(m.upload_date.as_deref(), Some("20220512"));
        assert_eq!(m.description.as_deref(), Some("It's on"));
        assert_eq!(m.uploader.as_deref(), Some("This is Fire"));
    }
}
