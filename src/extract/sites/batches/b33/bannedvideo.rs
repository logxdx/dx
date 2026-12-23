//! Banned.Video (`banned.video/watch?id=<24 hex>`) through the Infowars media GraphQL API, as yt-dlp reads it: the
//! direct MP4 and the HLS stream, with the video's metadata. (When this was ported the API host answered with an
//! unrelated site, so it fails with the API's error.)

use crate::extract::util::{date_from_unix, jnum, jstr, query_param, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::{json, Value};

const QUERY: &str = "query GetVideoAndComments($id: String!) {\n    getVideo(id: $id) {\n        streamUrl\n        directUrl\n        unlisted\n        live\n        tags {\n            name\n        }\n        title\n        summary\n        playCount\n        largeImage\n        videoDuration\n        channel {\n            _id\n            title\n        }\n        createdAt\n    }\n}";

fn video_id(url: &str) -> Option<String> {
    if !crate::extract::util::regex_cached(r"^https?://(?:www\.)?banned\.video/watch\?").ok()?.is_match(url) {
        return None;
    }
    query_param(url, "id").filter(|i| i.len() == 24 && i.chars().all(|c| c.is_ascii_hexdigit()))
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn media_from(v: &Value, id: &str) -> Media {
    let mut formats = Vec::new();
    if let Some(d) = jstr(v, &["directUrl"]).filter(|u| u.starts_with("http")) {
        let mut f = Format::http("direct", &d, "mp4");
        f.preference = Some(1);
        formats.push(f);
    }
    if let Some(s) = jstr(v, &["streamUrl"]).filter(|u| u.starts_with("http")) {
        formats.push(Format::hls("hls", &s));
    }
    let ts = jstr(v, &["createdAt"]).and_then(|t| unix_from_iso(&t));
    // The API's titles end in a stray character, which yt-dlp drops.
    let title = jstr(v, &["title"]).map(|t| {
        let mut c = t.chars();
        c.next_back();
        c.as_str().to_string()
    });
    Media {
        id: id.to_string(),
        title: title.filter(|t| !t.is_empty()).unwrap_or_else(|| id.to_string()),
        extractor: "BannedVideo".into(),
        webpage_url: format!("https://banned.video/watch?id={id}"),
        description: jstr(v, &["summary"]),
        channel: jstr(v, &["channel", "title"]),
        channel_id: jstr(v, &["channel", "_id"]),
        view_count: jnum(v, &["playCount"]).map(|n| n as u64),
        thumbnail: jstr(v, &["largeImage"]).filter(|u| u.starts_with("http")),
        duration: jnum(v, &["videoDuration"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        is_live: v["live"].as_bool(),
        tags: v["tags"].as_array().map(|a| a.iter().filter_map(|t| jstr(t, &["name"])).collect()).unwrap_or_default(),
        formats,
        ..Default::default()
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let body = json!({"variables": {"id": id}, "operationName": "GetVideoAndComments", "query": QUERY});
    let d = http.post_json("https://api.infowarsmedia.com/graphql", &body, &[]).await.map_err(|e| {
        if e.code == "EXTRACT_FAILED" {
            ExtractError::unavailable("Banned.Video: its API no longer answers")
        } else {
            e
        }
    })?;
    let v = &d["data"]["getVideo"];
    if !v.is_object() {
        return Err(ExtractError::unavailable("Banned.Video: no such video"));
    }
    let m = media_from(v, &id);
    if m.formats.is_empty() {
        return Err(ExtractError::unavailable("Banned.Video: no stream for this video"));
    }
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(video_id("https://banned.video/watch?id=5e7a859644e02200c6ef5f11").as_deref(), Some("5e7a859644e02200c6ef5f11"));
        assert!(!matches("https://banned.video/watch?id=5e7a85"));
        assert!(!matches("https://banned.video/channel/5e7a859644e02200c6ef5f11"));
    }

    #[test]
    fn video() {
        let m = media_from(
            &json!({"title": "China Mutated Coronavirus!", "directUrl": "https://d/x.mp4", "streamUrl": "https://s/x.m3u8", "createdAt": "2020-03-24T22:10:30.611Z",
                "channel": {"_id": "5b885d33e6646a0015a6fa2d", "title": "Infowars"}, "tags": [{"name": "a"}], "live": false}),
            "5e7a859644e02200c6ef5f11",
        );
        assert_eq!(m.title, "China Mutated Coronavirus");
        assert_eq!(m.formats.len(), 2);
        assert_eq!(m.upload_date.as_deref(), Some("20200324"));
        assert_eq!(m.tags, vec!["a".to_string()]);
    }
}
