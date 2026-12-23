//! Roya TV live channels (`[en.]roya.tv/live-stream/<n>`): the ticket API signs the channel's HLS link; the channel
//! name comes from the schedule API.

use super::common::re;
use crate::extract::util::jstr;
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;
use std::sync::OnceLock;

fn channel_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:en\.)?roya\.tv/live-stream/(\d+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    channel_id(url).is_some()
}

fn channel_title(schedule: &Value, id: &str) -> Option<String> {
    schedule["data"][0]["channel"].as_array()?.iter().find(|c| jstr(c, &["id"]).as_deref() == Some(id)).and_then(|c| jstr(c, &["title"]))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = channel_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let t = http.get_json(&format!("https://ticket.roya-tv.com/api/v5/fastchannel/{id}"), &[]).await?;
    let stream = jstr(&t, &["data", "secured_url"]).ok_or_else(|| ExtractError::new("NOT_LIVE", "Roya TV: this channel has no live stream now"))?;
    let schedule = http.get_json("https://backend.roya.tv/api/v01/channels/schedule-pagination", &[]).await.unwrap_or(Value::Null);
    Ok(Extracted::Video(Media {
        title: channel_title(&schedule, &id).unwrap_or_else(|| format!("Roya TV {id}")),
        id,
        extractor: "RoyaLive".into(),
        webpage_url: url.to_string(),
        is_live: Some(true),
        formats: vec![Format::hls("hls", &stream)],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links_and_title() {
        assert_eq!(channel_id("https://en.roya.tv/live-stream/1").as_deref(), Some("1"));
        assert_eq!(channel_id("https://roya.tv/live-stream/21").as_deref(), Some("21"));
        assert!(!matches("https://roya.tv/news"));
        let s = json!({"data": [{"channel": [{"id": 1, "title": "Roya TV"}, {"id": 21, "title": "Roya News"}]}]});
        assert_eq!(channel_title(&s, "21").as_deref(), Some("Roya News"));
    }
}
