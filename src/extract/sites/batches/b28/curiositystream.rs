//! CuriosityStream (`[app.]curiositystream.com/video/<id>`, `/series/<id>`, `/collection/<id>`,
//! `/collections/<id>`): the media API lists a video's HLS/DASH masters and files only for subscribers, signed in
//! through the site's `auth_token` cookie (`--cookies`); without it the API answers no encodings (LOGIN_REQUIRED).
//! Series and collections list their videos (and sub-series) for anyone.

use super::common::re;
use crate::extract::util::{jnum, jstr};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle};
use serde_json::Value;
use std::sync::OnceLock;

#[derive(Debug, PartialEq)]
enum Kind {
    Video(String),
    Series(String),
    Collections(String),
}

fn kind(url: &str) -> Option<Kind> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"^https?://(?:app\.)?curiositystream\.com/(video|series|collection|collections)/(\d+)").captures(url)?;
    let id = c[2].to_string();
    Some(match &c[1] {
        "video" => Kind::Video(id),
        "collections" => Kind::Collections(id),
        _ => Kind::Series(id),
    })
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// The `auth_token` cookie (URL-decoded), when the user passed one.
fn auth_token(http: &Http) -> Option<String> {
    let h = http.cookie_header("https://curiositystream.com/")?;
    let v = h.split(';').filter_map(|p| p.trim().split_once('=')).find(|(k, _)| *k == "auth_token")?.1;
    let mut out = Vec::with_capacity(v.len());
    let mut rest = v.as_bytes();
    while let Some((&c, tail)) = rest.split_first() {
        let hex = (c == b'%').then(|| tail.get(..2)).flatten().and_then(|h| u8::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok());
        match hex {
            Some(b) => {
                out.push(b);
                rest = &tail[2..];
            }
            None => {
                out.push(c);
                rest = tail;
            }
        }
    }
    String::from_utf8(out).ok().filter(|s| !s.is_empty())
}

async fn api(http: &Http, url: &str) -> Result<Value> {
    let token = auth_token(http);
    let h: Vec<(&str, &str)> = token.as_deref().map(|t| vec![("X-Auth-Token", t)]).unwrap_or_default();
    let (status, v) = http.get_json_status(url, &h).await?;
    if let Some(e) = v["error"]["message"].as_str().map(str::to_string).or_else(|| {
        v["error"]["message"].as_object().map(|o| o.values().filter_map(Value::as_str).collect::<Vec<_>>().join(", "))
    }) {
        return Err(if status == 401 || status == 403 { ExtractError::login(format!("CuriosityStream: {e}")) } else { ExtractError::unavailable(format!("CuriosityStream: {e}")) });
    }
    if status >= 400 {
        return Err(ExtractError::new("HTTP_STATUS", format!("CuriosityStream: the API answered {status}")));
    }
    Ok(v["data"].clone())
}

/// The formats of one `encodings` list.
fn encoding_formats(media: &Value, kind: &str) -> Vec<Format> {
    let mut out = Vec::new();
    for e in media["encodings"].as_array().into_iter().flatten() {
        if let Some(u) = jstr(e, &["master_playlist_url"]) {
            out.push(if kind == "m3u8" { Format::hls("hls", &u) } else { Format::dash("dash", &u) });
        }
        for u in [jstr(e, &["url"]), jstr(e, &["file_url"])].into_iter().flatten() {
            if u.starts_with("rtmp") {
                continue;
            }
            let mut f = Format::http("http", &u, &jstr(e, &["container_type"]).unwrap_or_else(|| "mp4".into()));
            f.width = jnum(e, &["width"]).map(|w| w as u32);
            f.height = jnum(e, &["height"]).map(|h| h as u32);
            f.filesize = jnum(e, &["size_in_bytes"]).map(|s| s as u64);
            f.vcodec = jstr(e, &["video_codec"]);
            f.acodec = jstr(e, &["audio_codec"]);
            f.abr = jnum(e, &["audio_bitrate"]);
            out.push(f);
        }
    }
    out
}

async fn video(http: &Http, url: &str, id: &str) -> Result<Media> {
    let mut formats = Vec::new();
    let mut media = Value::Null;
    for kind in ["m3u8", "mpd"] {
        media = api(http, &format!("https://api.curiositystream.com/v1/media/{id}?encodingsNew=true&encodingsFormat={kind}")).await?;
        formats.extend(encoding_formats(&media, kind));
    }
    if formats.is_empty() {
        return Err(if media["is_free"].as_bool() == Some(true) {
            ExtractError::unavailable("CuriosityStream: no stream for this video")
        } else {
            ExtractError::login("CuriosityStream: videos are for subscribers; pass --cookies from a signed-in browser session")
        });
    }
    let mut subtitles = std::collections::BTreeMap::new();
    for c in media["closed_captions"].as_array().into_iter().flatten() {
        let Some(u) = jstr(c, &["file"]) else { continue };
        let lang = jstr(c, &["code"]).or_else(|| jstr(c, &["language"])).unwrap_or_else(|| "en".into());
        let ext = crate::extract::util::url_ext(&u).unwrap_or_else(|| "vtt".into());
        subtitles.entry(lang).or_insert_with(Vec::new).push(Subtitle { url: u, ext, name: None });
    }
    Ok(Media {
        id: id.to_string(),
        title: jstr(&media, &["title"]).unwrap_or_else(|| id.to_string()),
        extractor: "curiositystream".into(),
        webpage_url: url.to_string(),
        description: jstr(&media, &["description"]),
        duration: jnum(&media, &["duration"]),
        thumbnail: jstr(&media, &["image_large"]).or_else(|| jstr(&media, &["image_medium"])),
        channel: jstr(&media, &["display_tag"]).filter(|s| !s.is_empty()),
        formats,
        subtitles,
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (api_url, id, extractor) = match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Video(id) => return Ok(Extracted::Video(video(http, url, &id).await?)),
        Kind::Series(id) => (format!("https://api.curiositystream.com/v2/series/{id}"), id, "curiositystream:series"),
        Kind::Collections(id) => (format!("https://api.curiositystream.com/v2/collections/{id}"), id, "curiositystream:collections"),
    };
    let c = api(http, &api_url).await?;
    let entries = c["media"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| {
            let mid = m["id"].as_u64()?.to_string();
            let kind = if m["is_collection"].as_bool() == Some(true) { "series" } else { "video" };
            Some(Entry { url: format!("https://curiositystream.com/{kind}/{mid}"), id: Some(mid), title: jstr(m, &["title"]), duration: jnum(m, &["duration"]), ..Default::default() })
        })
        .collect();
    Ok(Extracted::Playlist(Playlist {
        title: jstr(&c, &["title"]).unwrap_or_else(|| id.clone()),
        id,
        extractor: extractor.into(),
        webpage_url: url.to_string(),
        uploader: None,
        entries,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links() {
        assert_eq!(kind("http://app.curiositystream.com/video/2"), Some(Kind::Video("2".into())));
        assert_eq!(kind("https://curiositystream.com/series/2"), Some(Kind::Series("2".into())));
        assert_eq!(kind("https://curiositystream.com/collection/2"), Some(Kind::Series("2".into())));
        assert_eq!(kind("https://curiositystream.com/collections/86"), Some(Kind::Collections("86".into())));
        assert_eq!(kind("https://curiositystream.com/browse"), None);
        let f = encoding_formats(&json!({"encodings":[{"master_playlist_url":"https://h/m.m3u8","file_url":"https://h/a.mp4","width":1280,"height":720}]}), "m3u8");
        assert_eq!(f.len(), 2);
        assert_eq!(f[1].height, Some(720));
    }
}
