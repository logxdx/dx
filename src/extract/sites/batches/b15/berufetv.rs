//! BerufeTV, the Bundesagentur für Arbeit's job films (`web.arbeitsagentur.de/berufetv/.../film;filmId=<id>`): the
//! movingimage player's sources (HLS and MP4 renditions, subtitles), with title and description from the BerufeTV
//! film list.

use crate::extract::util::{host, jnum, jstr};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle};
use serde_json::Value;

/// The player the BerufeTV web app embeds (its `player-id`); the older one still answers as a fallback.
const PLAYERS: [&str; 2] = ["Ci_N43oWX_WWMosW3q-mwR", "8YRzUk6pTzmBdrsLe9Y88W"];
/// The client id the web app sends as `X-API-Key` (from its public page config).
const API_KEY: &str = "infosysbub-berufetv";

pub fn matches(url: &str) -> bool {
    film_id(url).is_some()
}

fn film_id(url: &str) -> Option<String> {
    if host(url) != "web.arbeitsagentur.de" {
        return None;
    }
    let path = url::Url::parse(url).ok()?.path().to_string();
    if !path.starts_with("/berufetv/") {
        return None;
    }
    let (_, rest) = path.split_once("/film;filmId=")?;
    let id: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-').collect();
    (!id.is_empty()).then_some(id)
}

fn formats(video: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    for (key, list) in video["videoSources"]["html"].as_object().into_iter().flatten() {
        let Some(src) = list.get(0).and_then(|s| jstr(s, &["source"])) else { continue };
        let mime = list[0]["mimeType"].as_str().unwrap_or_default();
        if key == "auto" || mime.contains("mpegurl") {
            out.push(Format::hls("hls", &src));
        } else {
            let mut f = Format::http(key, &src, crate::extract::util::mime_ext(mime).unwrap_or("mp4"));
            f.height = key.trim_end_matches('p').parse().ok();
            out.push(f);
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = film_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let mut video = Value::Null;
    for p in PLAYERS {
        if let Ok(v) = http.get_json(&format!("https://d.video-cdn.net/play/player/{p}/video/{id}"), &[]).await {
            video = v;
            break;
        }
    }
    if video.is_null() {
        return Err(ExtractError::unavailable("BerufeTV: this film is not available (any more)"));
    }
    let list = http
        .get_json("https://rest.arbeitsagentur.de/infosysbub/berufetv/pc/v1/film-metadata", &[("X-API-Key", API_KEY)])
        .await
        .unwrap_or(Value::Null);
    let meta = list["metadaten"].as_array().and_then(|a| a.iter().find(|m| m["miId"].as_str() == Some(id.as_str()))).cloned().unwrap_or(Value::Null);
    let mut media = Media {
        id: id.clone(),
        title: jstr(&meta, &["titel"]).or_else(|| jstr(&video, &["videoMetaData", "title"])).unwrap_or_else(|| id.clone()),
        extractor: "BerufeTV".into(),
        webpage_url: url.to_string(),
        description: jstr(&meta, &["beschreibung"]).map(|d| d.trim().to_string()).filter(|d| !d.is_empty()),
        thumbnail: jstr(&meta, &["thumbnail"]).or_else(|| Some(format!("https://asset-out-cdn.video-cdn.net/private/videos/{id}/thumbnails/active"))),
        duration: jnum(&video, &["duration"]).map(|d| d / 1000.0).or_else(|| jnum(&meta, &["duration"])),
        tags: meta["themengebiete"].as_array().into_iter().flatten().filter_map(|t| t.as_str().map(str::to_string)).collect(),
        formats: formats(&video),
        ..Default::default()
    };
    for t in video["videoTracks"].as_array().into_iter().flatten() {
        if t["type"].as_str() != Some("SUBTITLES") {
            continue;
        }
        let (Some(src), Some(lang)) = (jstr(t, &["source"]), jstr(t, &["language"])) else { continue };
        media.subtitles.entry(lang).or_default().push(Subtitle { url: src, ext: "vtt".into(), name: jstr(t, &["label"]) });
    }
    if media.formats.is_empty() {
        return Err(ExtractError::unavailable("BerufeTV gave no stream for this film"));
    }
    Ok(Extracted::Video(media))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(
            film_id("https://web.arbeitsagentur.de/berufetv/studienberufe/wirtschaftswissenschaften/wirtschaftswissenschaften-volkswirtschaft/film;filmId=DvKC3DUpMKvUZ_6fEnfg3u").as_deref(),
            Some("DvKC3DUpMKvUZ_6fEnfg3u")
        );
        assert_eq!(film_id("https://web.arbeitsagentur.de/berufetv/x/film;filmId=CUMwNTomareVuvjGCCwE-_").as_deref(), Some("CUMwNTomareVuvjGCCwE-_"));
        assert_eq!(film_id("https://web.arbeitsagentur.de/berufetv/"), None);
        assert_eq!(film_id("https://web.arbeitsagentur.de/other/film;filmId=x"), None);
    }

    #[test]
    fn sources() {
        let v = serde_json::json!({"videoSources": {"html": {
            "auto": [{"mimeType": "application/vnd.apple.mpegurl", "source": "https://vod/master.m3u8"}],
            "720p": [{"mimeType": "video/mp4", "source": "https://a/aaa2356"}]}}});
        let f = formats(&v);
        assert_eq!(f.len(), 2);
        let mp4 = f.iter().find(|f| f.format_id == "720p").unwrap();
        assert_eq!((mp4.height, mp4.ext.as_str()), (Some(720), "mp4"));
    }
}
