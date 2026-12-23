//! Mave podcasts (`<channel>.mave.digital/ep-<n>` episodes, `<channel>.mave.digital` channels) through the site's
//! API: an episode's MP3 on the storage host, a channel's episodes page by page (50 a page).

use super::common::{clean_html, re};
use crate::extract::util::{date_from_unix, jnum, jstr, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;
use std::sync::OnceLock;

const API: &str = "https://api.mave.digital/v1/website";
/// The site's own CDN; yt-dlp's storage host (`store.cloud.mts.ru/mave/`) holds the same paths but isn't reachable
/// from everywhere, so it is the second choice.
const STORAGE: &str = "https://cdn.mave.digital/";
#[cfg(test)]
const STORAGE_MTS: &str = "https://store.cloud.mts.ru/mave/";

/// (channel, episode code).
fn parts(url: &str) -> Option<(String, Option<String>)> {
    static EP: OnceLock<regex::Regex> = OnceLock::new();
    static CH: OnceLock<regex::Regex> = OnceLock::new();
    if let Some(c) = re(&EP, r"^https?://([\w-]+)\.mave\.digital/ep-(\d+)").captures(url) {
        return Some((c[1].to_string(), Some(c[2].to_string())));
    }
    let c = re(&CH, r"^https?://([\w-]+)\.mave\.digital/?(?:$|[?#])").captures(url)?;
    (&c[1] != "www" && &c[1] != "api").then(|| (c[1].to_string(), None))
}

pub fn matches(url: &str) -> bool {
    parts(url).is_some()
}

fn storage(path: &str) -> String {
    storage_on(STORAGE, path)
}

fn storage_on(base: &str, path: &str) -> String {
    if path.starts_with("http") {
        path.to_string()
    } else {
        format!("{base}{}", path.trim_start_matches('/'))
    }
}

/// The episode's MP3 on the site's CDN (the MTS storage copy is left out: `-f worst` would pick it, and it isn't
/// reachable from everywhere).
fn audio_formats(audio: &str) -> Vec<Format> {
    vec![Format::http("mp3", &storage(audio), "mp3").audio_only("mp3")]
}

/// yt-dlp's link for the same file.
#[cfg(test)]
fn mts_url(audio: &str) -> String {
    storage_on(STORAGE_MTS, audio)
}

fn episode(ep: &Value, channel: &str, chan: &Value) -> Result<Media> {
    let audio = jstr(ep, &["audio"]).ok_or_else(|| ExtractError::unavailable("Mave: this episode has no audio (private?)"))?;
    let code = jnum(ep, &["code"]).map(|c| c as u64).unwrap_or(0);
    let id = jstr(ep, &["id"]).unwrap_or_else(|| format!("{channel}-{code}"));
    let ts = jstr(ep, &["publish_date"]).and_then(|t| unix_from_iso(&t));
    let reaction = |t: &str| {
        ep["reactions"].as_array()?.iter().find(|r| r["type"].as_str() == Some(t)).and_then(|r| jnum(r, &["count"])).map(|n| n as u64)
    };
    Ok(Media {
        title: jstr(ep, &["title"]).unwrap_or_else(|| id.clone()),
        id,
        extractor: "mave".into(),
        webpage_url: format!("https://{channel}.mave.digital/ep-{code}"),
        description: jstr(ep, &["description"]).map(|d| clean_html(&d)).filter(|d| !d.is_empty()),
        duration: jnum(ep, &["duration"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        view_count: jnum(ep, &["listenings"]).map(|n| n as u64),
        like_count: reaction("like"),
        age_limit: (ep["is_explicit"].as_bool() == Some(true)).then_some(18),
        channel: jstr(chan, &["title"]),
        channel_id: Some(channel.to_string()),
        uploader: jstr(chan, &["author"]),
        thumbnail: jstr(ep, &["image"]).or_else(|| jstr(chan, &["image"])).map(|p| storage(&p)),
        formats: audio_formats(&audio),
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (channel, code) = parts(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let chan = http.get_json(&format!("{API}/{channel}/"), &[]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("Mave: no such podcast"),
        _ => e,
    })?;
    let chan = chan["podcast"].clone();
    if let Some(code) = code {
        let ep = http.get_json(&format!("{API}/{channel}/episodes/{code}"), &[]).await.map_err(|e| match e.code {
            "NOT_FOUND" => ExtractError::unavailable("Mave: no such episode"),
            _ => e,
        })?;
        return Ok(Extracted::Video(episode(&ep, &channel, &chan)?));
    }
    let count = jnum(&chan, &["episodes_count"]).unwrap_or(0.0) as usize;
    let mut entries = Vec::new();
    for page in 1..=count.div_ceil(50).max(1) {
        let v = http.get_json(&format!("{API}/{channel}/episodes?view=all&page={page}&sort=newest&format=all"), &[]).await?;
        let eps = v["episodes"].as_array().cloned().unwrap_or_default();
        if eps.is_empty() {
            break;
        }
        for ep in eps.iter().filter(|e| jstr(e, &["audio"]).is_some()) {
            let Some(code) = jnum(ep, &["code"]).map(|c| c as u64) else { continue };
            entries.push(Entry {
                url: format!("https://{channel}.mave.digital/ep-{code}"),
                id: jstr(ep, &["id"]),
                title: jstr(ep, &["title"]),
                duration: jnum(ep, &["duration"]),
                uploader: jstr(&chan, &["author"]),
            });
        }
    }
    Ok(Extracted::Playlist(Playlist {
        title: jstr(&chan, &["title"]).unwrap_or_else(|| channel.clone()),
        id: channel,
        extractor: "mave:channel".into(),
        webpage_url: url.to_string(),
        uploader: jstr(&chan, &["author"]),
        entries,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(parts("https://ochenlichnoe.mave.digital/ep-25"), Some(("ochenlichnoe".into(), Some("25".into()))));
        assert_eq!(parts("https://budem.mave.digital/"), Some(("budem".into(), None)));
        assert_eq!(parts("https://geekcity.mave.digital"), Some(("geekcity".into(), None)));
        assert!(parts("https://www.mave.digital/").is_none());
        assert!(parts("https://budem.mave.digital/about").is_none());
    }

    #[test]
    fn data() {
        let ep = serde_json::json!({"id": "4035f587", "code": 25, "title": "Между мной и миром", "duration": 3744,
            "audio": "storage/podcasts/2e/episodes/4035.mp3", "publish_date": "2025-05-21T08:48:20.466Z", "listenings": 1083,
            "is_explicit": true, "reactions": [{"type": "like", "count": "4"}, {"type": "dislike", "count": "0"}]});
        let chan = serde_json::json!({"title": "Очень личное", "author": "Самарский университет"});
        let m = episode(&ep, "ochenlichnoe", &chan).unwrap();
        assert_eq!(m.formats[0].url, "https://cdn.mave.digital/storage/podcasts/2e/episodes/4035.mp3");
        assert_eq!(m.formats.len(), 1);
        assert_eq!(mts_url("storage/podcasts/2e/episodes/4035.mp3"), "https://store.cloud.mts.ru/mave/storage/podcasts/2e/episodes/4035.mp3");
        assert_eq!((m.like_count, m.age_limit, m.view_count), (Some(4), Some(18), Some(1083)));
        assert_eq!(m.webpage_url, "https://ochenlichnoe.mave.digital/ep-25");
        assert_eq!(m.channel.as_deref(), Some("Очень личное"));
    }
}
