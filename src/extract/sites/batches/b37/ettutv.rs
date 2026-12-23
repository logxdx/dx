//! ETTU TV, European table tennis (`www.ettu.tv/<lang>/playerpage/<id>`): the content API's player settings name
//! the match and a stream-access link, which answers (to an empty POST) the HLS playlist.

use super::common::re;
use crate::extract::util::{date_from_unix, jstr, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;
use std::sync::OnceLock;

fn video_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?ettu\.tv/[^?#]+/playerpage/([0-9]+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn media(id: String, settings: &Value, stream: String, url: &str) -> Media {
    let timestamp = jstr(settings, &["date"]).and_then(|d| unix_from_iso(&d));
    Media {
        title: jstr(settings, &["title"]).unwrap_or_else(|| id.clone()),
        extractor: "EttuTv".into(),
        webpage_url: url.to_string(),
        description: jstr(settings, &["metaInformation", "competition"]),
        thumbnail: jstr(settings, &["image"]).filter(|u| u.starts_with("http")),
        timestamp,
        upload_date: timestamp.map(date_from_unix),
        is_live: settings["isLivestream"].as_bool(),
        formats: vec![Format::hls("hls", &stream)],
        id,
        ..Default::default()
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let api = format!("https://www.ettu.tv/api/v3/contents/{id}/player-settings?language=en&showTitle=true&device=desktop");
    let settings = http
        .get_json(&api, &[("Accept", "application/json")])
        .await
        .map_err(|e| if e.code == "EXTRACT_FAILED" { ExtractError::unavailable("ETTU TV: the player API is gone (the site has moved to a new platform)") } else { e })?;
    let access = jstr(&settings, &["streamAccess"]).ok_or_else(|| ExtractError::unavailable("ETTU TV: no stream for this video"))?;
    let resp = http.post_empty(&access, &[("Referer", url)]).await?;
    let stream = jstr(&resp, &["data", "stream"]).ok_or_else(|| ExtractError::unavailable("ETTU TV: stream access refused"))?;
    Ok(Extracted::Video(media(id, &settings, stream, url)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls_and_parse() {
        assert_eq!(video_id("https://www.ettu.tv/en-int/playerpage/1573849").as_deref(), Some("1573849"));
        assert!(!matches("https://www.ettu.tv/en-int/videos"));
        let s = json!({"title": "Ni Xia Lian - Shao Jieni", "metaInformation": {"competition": "ITTF Europe Top 16 Cup"},
            "date": "2023-02-25T18:10:00Z", "image": "https://x/y.jpg", "isLivestream": false});
        let m = media("1573849".into(), &s, "https://x/m.m3u8".into(), "u");
        assert_eq!(m.timestamp, Some(1677348600));
        assert_eq!(m.upload_date.as_deref(), Some("20230225"));
        assert_eq!(m.description.as_deref(), Some("ITTF Europe Top 16 Cup"));
    }
}
