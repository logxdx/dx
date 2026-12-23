//! Telewebion (Iran): episodes (`telewebion.ir/episode/<id>`, decimal or `0x` hex) through the site's GraphQL
//! (`graph.telewebion.ir/graphql`, `queryEpisode`) and the channel CDN's HLS playlist
//! (`cdna.telewebion.ir/<channel>/episode/<hex id>/playlist.m3u8`). The service refuses connections from outside Iran
//! (HTTP 403), which dx answers with GEO_BLOCKED.

use crate::extract::util::{jnum, jstr, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use regex::Regex;
use serde_json::{json, Value};
use std::sync::OnceLock;

fn episode_id(url: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^https?://(?:www\.)?telewebion\.ir/episode/(0x[a-fA-F\d]+|\d+)").unwrap());
    re.captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    episode_id(url).is_some()
}

/// The id as the API wants it: `0x` hex.
fn hex_id(id: &str) -> Option<String> {
    if id.starts_with("0x") {
        return Some(id.to_string());
    }
    id.parse::<u64>().ok().map(|n| format!("{n:#x}"))
}

const QUERY: &str = "query getEpisodeDetail($EpisodeId: [ID!]) @cacheControl(maxAge: 60) {queryEpisode(filter: {EpisodeID: $EpisodeId}, first: 1) {\n  title\n  program {\n    ProgramID\n    title\n  }\n  image\n  view_count\n  duration\n  started_at\n  created_at\n  channel {\n    ChannelID\n    name\n    descriptor\n  }\n  tags {\n    name\n  }\n}\n}\n";

fn media_from(data: &Value, id: &str, url: &str) -> Result<Media> {
    let ep = data["queryEpisode"].get(0).ok_or_else(|| ExtractError::unavailable("Telewebion: no such episode"))?;
    let descriptor = jstr(ep, &["channel", "descriptor"]).ok_or_else(|| ExtractError::unavailable("Telewebion: the episode names no channel"))?;
    let created = jstr(ep, &["created_at"]).and_then(|t| unix_from_iso(&t));
    Ok(Media {
        id: id.to_string(),
        title: jstr(ep, &["title"]).unwrap_or_else(|| id.to_string()),
        extractor: "Telewebion".into(),
        webpage_url: url.to_string(),
        view_count: jnum(ep, &["view_count"]).map(|v| v as u64),
        duration: jnum(ep, &["duration"]),
        timestamp: created,
        upload_date: created.map(crate::extract::util::date_from_unix),
        tags: ep["tags"].as_array().into_iter().flatten().filter_map(|t| jstr(t, &["name"])).collect(),
        channel: jstr(ep, &["channel", "name"]),
        channel_id: jstr(ep, &["channel", "ChannelID"]),
        thumbnail: jstr(ep, &["image"]).map(|i| format!("https://static.telewebion.ir/episodeImages/{i}/default")),
        formats: vec![Format::hls("hls", &format!("https://cdna.telewebion.ir/{descriptor}/episode/{id}/playlist.m3u8"))],
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = episode_id(url).and_then(|i| hex_id(&i)).ok_or_else(|| ExtractError::unsupported(url))?;
    let body = json!({"operationName": "getEpisodeDetail", "query": QUERY, "variables": {"EpisodeId": id}});
    let v = http
        .post_json("https://graph.telewebion.ir/graphql", &body, &[("Accept", "application/json")])
        .await
        .map_err(|e| {
            if e.code == "HTTP_FORBIDDEN" {
                ExtractError::new("GEO_BLOCKED", "Telewebion refused the request (403); the service is only available in Iran")
            } else {
                e
            }
        })?;
    if let Some(errs) = v["errors"].as_array().filter(|a| !a.is_empty()) {
        let msg: Vec<String> = errs.iter().filter_map(|e| jstr(e, &["message"])).collect();
        return Err(ExtractError::unavailable(format!("Telewebion: {}", if msg.is_empty() { "unknown GraphQL error".into() } else { msg.join(", ") })));
    }
    media_from(&v["data"], &id, url).map(Extracted::Video)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(episode_id("http://www.telewebion.ir/episode/0x1b3139c/").as_deref(), Some("0x1b3139c"));
        assert_eq!(episode_id("https://telewebion.ir/episode/162175536").as_deref(), Some("162175536"));
        assert!(!matches("https://telewebion.ir/live/tv3"));
        assert_eq!(hex_id("162175536").as_deref(), Some("0x9aa9a50"));
        assert_eq!(hex_id("0x1b3139c").as_deref(), Some("0x1b3139c"));
    }

    #[test]
    fn episode() {
        let d: Value = serde_json::from_str(r#"{"queryEpisode":[{"title":"قرعه‌کشی","program":{"ProgramID":"1","title":"P"},"image":"abc",
            "view_count":10,"duration":120,"created_at":"2023-10-21T10:00:00Z","channel":{"ChannelID":"c1","name":"شبکه 3","descriptor":"tv3"},
            "tags":[{"name":"a"}]}]}"#).unwrap();
        let m = media_from(&d, "0x9aa9a50", "u").unwrap();
        assert_eq!(m.formats[0].url, "https://cdna.telewebion.ir/tv3/episode/0x9aa9a50/playlist.m3u8");
        assert_eq!(m.upload_date.as_deref(), Some("20231021"));
        assert_eq!(m.thumbnail.as_deref(), Some("https://static.telewebion.ir/episodeImages/abc/default"));
        assert!(media_from(&serde_json::from_str(r#"{"queryEpisode":[]}"#).unwrap(), "x", "u").is_err());
    }
}
