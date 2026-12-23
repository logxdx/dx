//! Peloton classes (`members.onepeloton.com/classes/player/<id>`) and live sessions
//! (`members.onepeloton.com/player/live/<id>`, which point at their class). Classes need a Peloton membership: pass
//! `--cookies` from a signed-in members.onepeloton.com session. The stream token comes from
//! `api/subscription/stream`; video classes play through the members site's HLS proxy (which adds the captions).

use super::common::get_status;
use crate::extract::util::{date_from_unix, enc, host, jnum, jstr, path_parts};
use crate::extract::{Chapter, ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::{json, Value};

#[derive(Debug, PartialEq)]
enum Kind {
    Class(String),
    Live(String),
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn kind(url: &str) -> Option<Kind> {
    if host(url) != "members.onepeloton.com" {
        return None;
    }
    let p = path_parts(url);
    let p: Vec<&str> = p.iter().map(String::as_str).collect();
    let hex = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase());
    match p.as_slice() {
        ["classes", "player", id, ..] if hex(id) => Some(Kind::Class(id.to_string())),
        ["player", "live", id, ..] if hex(id) => Some(Kind::Live(id.to_string())),
        _ => None,
    }
}

const LOGIN: &str = "Peloton: classes need a membership (pass --cookies from a signed-in members.onepeloton.com session)";

/// `en-US` -> `en`, as the members site's HLS proxy wants the caption languages.
fn caption_langs(ride: &Value) -> String {
    ride["captions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|c| match c.split_once('-') {
            Some((l, r)) if l.chars().all(|x| x.is_ascii_lowercase()) && r.chars().all(|x| x.is_ascii_uppercase()) => l.to_string(),
            _ => c.to_string(),
        })
        .collect::<Vec<_>>()
        .join(",")
}

fn chapters(meta: &Value) -> Vec<Chapter> {
    meta["segments"]["segment_list"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| {
            let start = jnum(s, &["start_time_offset"])?;
            Some(Chapter { start_time: start, end_time: start + jnum(s, &["length"]).unwrap_or(0.0), title: jstr(s, &["name"]).unwrap_or_default() })
        })
        .collect()
}

async fn class(http: &Http, id: &str) -> Result<Extracted> {
    let (st, _, _) = get_status(http, "https://api.onepeloton.com/api/started_client_session", &[]).await?;
    if st == 401 || st == 403 {
        return Err(ExtractError::login(LOGIN));
    }
    let meta = http
        .get_json(&format!("https://api.onepeloton.com/api/ride/{id}/details?stream_source=multichannel"), &[])
        .await
        .map_err(|e| match e.code {
            "HTTP_FORBIDDEN" => ExtractError::login(LOGIN),
            "NOT_FOUND" => ExtractError::unavailable("Peloton: no such class"),
            _ => e,
        })?;
    let ride = &meta["ride"];
    if !ride.is_object() {
        return Err(ExtractError::parse("Peloton: no class data"));
    }
    let token = http
        .post_json("https://api.onepeloton.com/api/subscription/stream", &json!({}), &[])
        .await
        .map_err(|e| match e.code {
            "HTTP_FORBIDDEN" => ExtractError::new("HTTP_FORBIDDEN", "Peloton refused a stream token (stream limit reached, or no active membership)"),
            _ => e,
        })?;
    let token = jstr(&token, &["token"]).ok_or_else(|| ExtractError::parse("Peloton: no stream token"))?;
    let mut is_live = false;
    let formats = if jstr(ride, &["content_format"]).as_deref() == Some("audio") {
        let base = jstr(ride, &["vod_stream_url"]).ok_or_else(|| ExtractError::unavailable("Peloton: no stream for this class"))?;
        let u = format!("{base}?hdnea={}", enc(&token));
        if base.contains(".m3u8") {
            let mut f = Format::hls("audio", &u);
            f.ext = "m4a".into();
            vec![f.audio_only("aac")]
        } else {
            vec![Format::http("audio", &u, "m4a").audio_only("aac")]
        }
    } else if let Some(vod) = jstr(ride, &["vod_stream_url"]) {
        let u = format!(
            "https://members.onepeloton.com/.netlify/functions/m3u8-proxy?displayLanguage=en&acceptedSubtitles={}&url={vod}?hdnea={}",
            caption_langs(ride),
            enc(&enc(&token))
        );
        vec![Format::hls("hls", &u)]
    } else if let Some(live) = jstr(ride, &["live_stream_url"]) {
        is_live = true;
        vec![Format::hls("hls", &format!("{live}?hdnea={}", enc(&token)))]
    } else {
        return Err(ExtractError::unavailable("Peloton: no stream for this class"));
    };
    let ts = ride["original_air_time"].as_i64();
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title: jstr(ride, &["title"]).unwrap_or_else(|| id.to_string()),
        extractor: "peloton".into(),
        webpage_url: format!("https://members.onepeloton.com/classes/player/{id}"),
        thumbnail: jstr(ride, &["image_url"]),
        description: jstr(ride, &["description"]),
        uploader: jstr(ride, &["instructor", "name"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jnum(ride, &["length"]),
        tags: ride["equipment_tags"].as_array().into_iter().flatten().filter_map(|t| jstr(t, &["name"])).collect(),
        is_live: Some(is_live),
        chapters: chapters(&meta),
        formats,
        ..Default::default()
    }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Class(id) => class(http, &id).await,
        Kind::Live(id) => {
            let p = http.get_json(&format!("https://api.onepeloton.com/api/peloton/{id}"), &[]).await.map_err(|e| match e.code {
                "HTTP_FORBIDDEN" => ExtractError::login(LOGIN),
                "NOT_FOUND" => ExtractError::unavailable("Peloton: no such live session"),
                _ => e,
            })?;
            let ride = jstr(&p, &["ride_id"]).ok_or_else(|| ExtractError::unavailable("Peloton: this session has no class"))?;
            let pre_start = p["is_live"].as_bool() == Some(true) && p["is_encore"].as_bool() != Some(true) && jstr(&p, &["status"]).as_deref() == Some("PRE_START");
            if pre_start {
                return Err(ExtractError::unavailable("Peloton: this live ride has not started"));
            }
            Ok(Extracted::Url { url: format!("https://members.onepeloton.com/classes/player/{ride}") })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(
            kind("https://members.onepeloton.com/classes/player/0e9653eb53544eeb881298c8d7a87b86"),
            Some(Kind::Class("0e9653eb53544eeb881298c8d7a87b86".into()))
        );
        assert_eq!(
            kind("https://members.onepeloton.com/player/live/eedee2d19f804a9788f53aa8bd38eb1b"),
            Some(Kind::Live("eedee2d19f804a9788f53aa8bd38eb1b".into()))
        );
        assert_eq!(kind("https://members.onepeloton.com/classes"), None);
        assert_eq!(kind("https://www.onepeloton.com/classes/player/0e9653eb"), None);
    }

    #[test]
    fn parsing() {
        assert_eq!(caption_langs(&json!({"captions": ["en-US", "es-ES", "de"]})), "en,es,de");
        let c = chapters(&json!({"segments": {"segment_list": [{"start_time_offset": 60, "length": 300, "name": "Warm Up"}]}}));
        assert_eq!((c[0].start_time, c[0].end_time, c[0].title.as_str()), (60.0, 360.0, "Warm Up"));
    }
}
