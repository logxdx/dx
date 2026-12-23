//! Rad (yt-dlp's RadLive, RadLiveSeason, RadLiveChannel): `rad.live/content/<feature|episode>/<uuid>` is one video
//! (its page's Next.js data, `props.pageProps.initialContentData`, holds the HLS link and the schema.org details),
//! `rad.live/content/season/<uuid>` lists a season's episodes from the same data, and
//! `rad.live/content/channel/<uuid>` lists a channel's features from the 12core GraphQL API.

use super::common::{link, next_data, playlist, rx};
use crate::extract::util::{date_from_unix, jstr, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::{json, Value};

const CHANNEL_QUERY: &str = r#"
query WebChannelListing ($lrn: ID!) {
  channel (id:$lrn) {
    name
    features {
      structured_data
    }
  }
}"#;

#[derive(Debug, PartialEq)]
enum Kind {
    Video(String, String),
    Season(String),
    Channel(String),
}

fn parse(url: &str) -> Option<Kind> {
    let c = rx(r"^https?://(?:www\.)?rad\.live/content/(feature|episode|season|channel)/([a-f0-9-]+)").captures(url)?;
    let id = c[2].to_string();
    Some(match &c[1] {
        "season" => Kind::Season(id),
        "channel" => Kind::Channel(id),
        t => Kind::Video(t.to_string(), id),
    })
}

pub fn matches(url: &str) -> bool {
    parse(url).is_some()
}

async fn content_info(http: &Http, url: &str) -> Result<Value> {
    let (_, html) = http.get_text(url, &[]).await.map_err(|e| {
        if e.code == "NOT_FOUND" {
            ExtractError::new("NOT_FOUND", "Rad: this content is gone")
        } else {
            e
        }
    })?;
    next_data(&html)
        .map(|d| d["props"]["pageProps"]["initialContentData"].clone())
        .filter(|v| v.is_object())
        .ok_or_else(|| ExtractError::parse("Rad: no content data on the page"))
}

fn video_media(info: &Value, kind: &str, id: &str, url: &str) -> Result<Media> {
    let v = &info[kind];
    let hls = jstr(v, &["assets", "videos", "0", "url"]).ok_or_else(|| ExtractError::unavailable("Rad: no video for this content"))?;
    let data = &v["structured_data"];
    let release = jstr(data, &["releasedEvent", "startDate"]).and_then(|d| unix_from_iso(&d));
    let channel = &info["channels"][0];
    let channel_id = jstr(channel, &["lrn"]).and_then(|l| l.rsplit(':').next().map(str::to_string)).filter(|s| !s.is_empty());
    Ok(Media {
        id: id.into(),
        title: jstr(v, &["title"]).unwrap_or_else(|| id.into()),
        extractor: "radlive".into(),
        webpage_url: url.into(),
        description: jstr(data, &["description"]),
        thumbnail: jstr(data, &["image", "contentUrl"]),
        timestamp: release,
        upload_date: release.map(date_from_unix),
        channel: jstr(channel, &["name"]),
        channel_id,
        formats: vec![Format::hls("hls", &hls)],
        ..Default::default()
    })
}

fn season_links(info: &Value) -> Vec<String> {
    info["season"]["episodes"].as_array().into_iter().flatten().filter_map(|e| jstr(e, &["structured_data", "url"])).collect()
}

fn channel_links(data: &Value) -> Vec<String> {
    data["features"].as_array().into_iter().flatten().filter_map(|f| jstr(f, &["structured_data", "url"])).collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match parse(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Video(kind, id) => {
            let info = content_info(http, url).await?;
            Ok(Extracted::Video(video_media(&info, &kind, &id, url)?))
        }
        Kind::Season(id) => {
            let info = content_info(http, url).await?;
            let entries = season_links(&info).iter().map(|u| link(u)).collect();
            Ok(playlist("radlive:season", &id, jstr(&info, &["season", "title"]), url, entries))
        }
        Kind::Channel(id) => {
            let body = json!({"query": CHANNEL_QUERY, "variables": {"lrn": format!("lrn:12core:media:content:channel:{id}")}});
            let gql = http.post_json("https://content.mhq.12core.net/graphql", &body, &[]).await?;
            let data = &gql["data"]["channel"];
            if !data.is_object() {
                return Err(ExtractError::new("NOT_FOUND", "Rad: no such channel"));
            }
            let entries = channel_links(data).iter().map(|u| link(u)).collect();
            Ok(playlist("radlive:channel", &id, jstr(data, &["name"]), url, entries))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_data() {
        assert_eq!(parse("https://rad.live/content/feature/dc5acfbc-761b-4bec-9564-df999905116a"), Some(Kind::Video("feature".into(), "dc5acfbc-761b-4bec-9564-df999905116a".into())));
        assert_eq!(parse("https://rad.live/content/season/08a290f7-c9ef-4e22-9105-c255995a2e75"), Some(Kind::Season("08a290f7-c9ef-4e22-9105-c255995a2e75".into())));
        assert_eq!(parse("https://rad.live/content/channel/5c4d8df4-6fa0-413c-81e3-873479b49274"), Some(Kind::Channel("5c4d8df4-6fa0-413c-81e3-873479b49274".into())));
        assert!(!matches("https://rad.live/content/series/abc"));
        let info = json!({"episode": {"title": "E1", "number": 1, "assets": {"videos": [{"url": "https://a/m.m3u8"}]},
            "structured_data": {"description": "d", "releasedEvent": {"startDate": "2021-01-02T00:00:00Z"}, "image": {"contentUrl": "https://a/t.jpg"}}},
            "channels": [{"name": "Proximity", "lrn": "lrn:12core:media:content:channel:9ce6dd01"}],
            "season": {"title": "S1", "episodes": [{"structured_data": {"url": "https://rad.live/content/episode/a1"}}]}});
        let m = video_media(&info, "episode", "x", "https://rad.live/content/episode/x").unwrap();
        assert_eq!((m.title.as_str(), m.channel_id.as_deref(), m.upload_date.as_deref()), ("E1", Some("9ce6dd01"), Some("20210102")));
        assert_eq!(season_links(&info), vec!["https://rad.live/content/episode/a1"]);
        assert_eq!(channel_links(&json!({"features": [{"structured_data": {"url": "https://rad.live/content/feature/f1"}}]})), vec!["https://rad.live/content/feature/f1"]);
    }
}
