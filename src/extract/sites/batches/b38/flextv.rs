//! TTingLive, formerly FlexTV (yt-dlp's FlexTV, `ttinglive`): a channel's live stream
//! (`ttinglive.com/channels/<id>/live`, `flextv.co.kr/channels/<id>/live`). `api.ttinglive.com/api/channels/<id>/stream`
//! lists the sources: an IVS HLS playlist and per-resolution HLS/FLV links. An offline channel answers 400.

use super::common::{get_status, re, status_error};
use crate::extract::util::{date_from_unix, jstr, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;
use std::sync::OnceLock;

const SITE: &str = "TTingLive";

fn channel_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    Some(re(&RE, r"^https?://(?:www\.)?(?:ttinglive\.com|flextv\.co\.kr)/channels/(\d+)/live").captures(url)?[1].to_string())
}

pub fn matches(url: &str) -> bool {
    channel_id(url).is_some()
}

fn formats(data: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    for s in data["sources"].as_array().into_iter().flatten().filter(|s| s.is_object()) {
        if s["format"].as_str() == Some("ivs") {
            if let Some(u) = jstr(s, &["url"]).filter(|u| u.starts_with("http")) {
                out.push(Format::hls("ivs", &u));
            }
        }
        for kind in ["hls", "flv"] {
            for r in s["urlDetail"][kind]["resolution"].as_array().into_iter().flatten() {
                let Some(u) = jstr(r, &["url"]).filter(|u| u.starts_with("http")) else { continue };
                let id = format!("{kind}{}", jstr(r, &["suffixName"]).unwrap_or_default());
                let mut f = if kind == "hls" { Format::hls(&id, &u) } else { Format::http(&id, &u, "flv") };
                f.height = jstr(r, &["resolution"]).and_then(|h| h.parse().ok());
                out.push(f);
            }
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = channel_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (status, _, body) = get_status(http, &format!("https://api.ttinglive.com/api/channels/{id}/stream?option=all"), &[]).await?;
    if status == 400 {
        return Err(ExtractError::unavailable(format!("{SITE}: channel {id} is not live")));
    }
    if !(200..300).contains(&status) {
        return Err(status_error(SITE, "the stream API", status));
    }
    let data: Value = serde_json::from_str(&body).map_err(|_| ExtractError::parse(format!("{SITE}: the stream API did not answer JSON")))?;
    let formats = formats(&data);
    if formats.is_empty() {
        return Err(ExtractError::unavailable(format!("{SITE}: channel {id} is not live")));
    }
    let ts = jstr(&data, &["stream", "createdAt"]).and_then(|d| unix_from_iso(&d));
    Ok(Extracted::Video(Media {
        title: jstr(&data, &["stream", "title"]).unwrap_or_else(|| id.clone()),
        id,
        extractor: "ttinglive".into(),
        webpage_url: url.to_string(),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnail: jstr(&data, &["thumbUrl"]),
        channel: jstr(&data, &["owner", "name"]),
        channel_id: jstr(&data, &["owner", "id"]),
        is_live: Some(true),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_sources() {
        assert_eq!(channel_id("https://www.flextv.co.kr/channels/231638/live").as_deref(), Some("231638"));
        assert_eq!(channel_id("https://www.ttinglive.com/channels/746/live").as_deref(), Some("746"));
        assert!(!matches("https://www.flextv.co.kr/channels/231638"));
        let d = serde_json::json!({"sources":[{"format":"ivs","url":"https://x.live-video.net/api/video/v1/a.m3u8"},
            {"format":"x","urlDetail":{"hls":{"resolution":[{"url":"https://h/720.m3u8","resolution":"720","suffixName":"_720"}]},
                                     "flv":{"resolution":[{"url":"https://h/720.flv","resolution":"720","suffixName":"_720"}]}}}]});
        let f = formats(&d);
        assert_eq!(f.iter().map(|f| f.format_id.as_str()).collect::<Vec<_>>(), ["ivs", "hls_720", "flv_720"]);
        assert_eq!((f[2].ext.as_str(), f[2].height), ("flv", Some(720)));
    }
}
