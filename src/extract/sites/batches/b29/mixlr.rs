//! Mixlr (`<channel>.mixlr.com/events/<id>` live events, `<channel>.mixlr.com/recordings/<id>` recordings) through
//! the v3 API. A live event is its progressive audio stream; one that has ended or not begun answers NOT_LIVE.

use super::common::{audio_codec, re};
use crate::extract::util::{date_from_unix, jnum, jstr, unix_from_iso, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;
use std::sync::OnceLock;

/// (channel, recording?, id).
fn parts(url: &str) -> Option<(String, bool, String)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"^https?://(?:www\.)?([\w-]+)\.mixlr\.com/(events|recordings)/(\d+)").captures(url)?;
    Some((c[1].to_string(), &c[2] == "recordings", c[3].to_string()))
}

pub fn matches(url: &str) -> bool {
    parts(url).is_some()
}

/// The event's stream: (url, ext) from the first `progressive_stream_url` of its included resources.
fn stream(v: &Value) -> Option<String> {
    v["included"].as_array()?.iter().find_map(|i| jstr(i, &["attributes", "progressive_stream_url"]).filter(|u| u.starts_with("http")))
}

fn event(v: &Value, channel: &str, id: &str, url: &str, now: i64, stream_ext: Option<String>) -> Result<Media> {
    let a = &v["data"]["attributes"];
    let starts = jstr(a, &["starts_at"]);
    let Some(src) = stream(v) else {
        let start_ts = starts.as_deref().and_then(unix_from_iso);
        return Err(match (jstr(a, &["ended_at"]), start_ts) {
            (Some(_), _) => ExtractError::new("NOT_LIVE", format!("Mixlr: event {id} on {channel} has ended")),
            (None, Some(t)) if t > now => ExtractError::new("NOT_LIVE", format!("Mixlr: this event will start at {}", starts.unwrap_or_default())),
            _ => ExtractError::new("NOT_LIVE", format!("Mixlr: {channel} is not broadcasting event {id} now")),
        });
    };
    let ext = stream_ext.or_else(|| url_ext(&src)).filter(|e| e != "octet-stream").unwrap_or_else(|| "mp3".into());
    let inc = v["included"].as_array().and_then(|i| i.first()).map(|i| &i["attributes"]).unwrap_or(&Value::Null);
    let ts = starts.as_deref().and_then(unix_from_iso);
    Ok(Media {
        id: id.to_string(),
        title: jstr(a, &["title"]).or_else(|| jstr(inc, &["title"])).unwrap_or_else(|| format!("{channel} live")),
        extractor: "Mixlr".into(),
        webpage_url: url.to_string(),
        description: jstr(a, &["description"]),
        uploader: Some(channel.to_string()),
        uploader_id: jstr(a, &["broadcaster_id"]),
        like_count: jnum(a, &["heart_count"]).or_else(|| jnum(inc, &["heart_count"])).map(|n| n as u64),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        is_live: Some(true),
        thumbnail: jstr(a, &["artwork_url"]),
        formats: vec![Format::http(&ext, &src, &ext).audio_only(audio_codec(&ext))],
        ..Default::default()
    })
}

fn recording(v: &Value, channel: &str, id: &str, url: &str) -> Result<Media> {
    let a = &v["data"]["attributes"];
    let src = jstr(a, &["url"]).filter(|u| u.starts_with("http")).ok_or_else(|| ExtractError::unavailable("Mixlr: this recording has no audio"))?;
    let ext = jstr(a, &["file_format"]).or_else(|| url_ext(&src)).unwrap_or_else(|| "mp3".into());
    let ts = jstr(a, &["created_at"]).or_else(|| jstr(a, &["started_at"])).and_then(|t| unix_from_iso(&t));
    Ok(Media {
        id: id.to_string(),
        title: jstr(a, &["title"]).unwrap_or_else(|| id.to_string()),
        extractor: "MixlrRecording".into(),
        webpage_url: url.to_string(),
        description: jstr(a, &["description"]),
        duration: jnum(a, &["duration"]),
        uploader: Some(channel.to_string()),
        uploader_id: jstr(a, &["user_id"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        formats: vec![Format::http(&ext, &src, &ext).audio_only(audio_codec(&ext))],
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (channel, is_rec, id) = parts(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let api = format!("https://api.mixlr.com/v3/channels/{channel}/{}/{id}", if is_rec { "recordings" } else { "events" });
    let (_, body) = http.get_text(&api, &[]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("Mixlr: no such event or recording"),
        _ => e,
    })?;
    if body.trim().is_empty() {
        return Err(ExtractError::unavailable("Mixlr: this recording is gone (the API answered no content)"));
    }
    let v: Value = serde_json::from_str(&body).map_err(|e| ExtractError::parse(format!("Mixlr: not JSON ({e})")))?;
    if is_rec {
        return Ok(Extracted::Video(recording(&v, &channel, &id, url)?));
    }
    // The stream's container, from its Content-Type (as yt-dlp's HEAD check does).
    let ext = match stream(&v) {
        Some(src) => http.probe(&src, &[]).await.ok().and_then(|(_, ct, _)| ct).and_then(|ct| crate::extract::util::mime_ext(&ct).map(str::to_string)),
        None => None,
    };
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    Ok(Extracted::Video(event(&v, &channel, &id, url, now, ext)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(parts("https://suncity-104-9fm.mixlr.com/events/4387115"), Some(("suncity-104-9fm".into(), false, "4387115".into())));
        assert_eq!(parts("https://www.brcountdown.mixlr.com/events/4395480"), Some(("brcountdown".into(), false, "4395480".into())));
        assert_eq!(parts("https://biblewayng.mixlr.com/recordings/2375193"), Some(("biblewayng".into(), true, "2375193".into())));
        assert!(parts("https://mixlr.com/").is_none());
    }

    #[test]
    fn events() {
        let live = serde_json::json!({"data": {"attributes": {"title": "Beats Revolution Countdown", "starts_at": "2025-07-12T21:00:00Z", "heart_count": 3}},
            "included": [{"attributes": {"live": true, "progressive_stream_url": "https://edge.mixlr.com/channel/abc"}}]});
        let m = event(&live, "brcountdown", "4395480", "https://u", 0, Some("aac".into())).unwrap();
        assert_eq!((m.formats[0].ext.as_str(), m.formats[0].acodec.as_deref()), ("aac", Some("aac")));
        assert_eq!(m.is_live, Some(true));
        assert_eq!(m.timestamp, Some(1752354000));
        let ended = serde_json::json!({"data": {"attributes": {"starts_at": "2025-07-08T03:02:44.478Z", "ended_at": "2025-07-16T15:45:03.511Z"}},
            "included": [{"type": "channel_summary", "attributes": {"live": true}}]});
        assert_eq!(event(&ended, "s", "1", "https://u", 0, None).unwrap_err().code, "NOT_LIVE");
        let rec = serde_json::json!({"data": {"attributes": {"url": "https://r/a.mp3", "file_format": "mp3", "title": "God's Jewels", "duration": 10968, "user_id": "8659190"}}});
        let m = recording(&rec, "biblewayng", "2375193", "https://u").unwrap();
        assert_eq!((m.title.as_str(), m.duration), ("God's Jewels", Some(10968.0)));
    }
}
