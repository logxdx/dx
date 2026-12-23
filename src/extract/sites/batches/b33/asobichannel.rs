//! ASOBI CHANNEL (`asobichannel.asobistore.jp/watch/<id>`, and `/tag/<tag>` pages as playlists), as yt-dlp reads it:
//! the item's metadata from the site's microCMS API (with the key its web app ships), then the VOD's HLS link (or the
//! live event's) from the video platform's API with a token from the site's token endpoint. When this was ported that
//! token endpoint answered 404 (the web player has moved to a WebSocket protocol), so videos answer an error naming
//! it; tags and metadata still work.

use super::common::next_data;
use crate::extract::util::{date_from_unix, jstr, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;

const MICROCMS_KEY: &str = "qRaKehul9AHU8KtL0dnq1OCLKnFec6yrbcz3";

#[derive(Debug, PartialEq)]
enum Kind {
    Watch(String),
    Tag(String),
}

fn kind(url: &str) -> Option<Kind> {
    let c = crate::extract::util::regex_cached(r"^https?://asobichannel\.asobistore\.jp/(watch/([\w-]+)|tag/([a-z0-9_-]+))").ok()?.captures(url)?;
    match (c.get(2), c.get(3)) {
        (Some(w), _) => Some(Kind::Watch(w.as_str().to_string())),
        (_, Some(t)) => Some(Kind::Tag(t.as_str().to_string())),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

async fn microcms(http: &Http, path: &str) -> Result<Value> {
    http.get_json(&format!("https://channel.microcms.io/api/v1/{path}"), &[("X-MICROCMS-API-KEY", MICROCMS_KEY)]).await
}

fn clean(s: &str) -> String {
    let t = crate::extract::util::regex_cached(r"<[^>]+>").map(|r| r.replace_all(s, "\n").into_owned()).unwrap_or_default();
    crate::extract::util::html_unescape(t.trim())
}

/// The metadata of a media item.
fn base_media(m: &Value) -> Media {
    let ts = jstr(m, &["publishedAt"]).and_then(|t| unix_from_iso(&t));
    let id = jstr(m, &["id"]).unwrap_or_default();
    Media {
        id: id.clone(),
        title: jstr(m, &["title"]).unwrap_or(id.clone()),
        extractor: "asobichannel".into(),
        webpage_url: format!("https://asobichannel.asobistore.jp/watch/{id}"),
        description: jstr(m, &["body"]).map(|b| clean(&b)).filter(|b| !b.is_empty()),
        thumbnail: jstr(m, &["contents", "video_thumb", "url"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        channel: jstr(m, &["channel", "name"]),
        channel_id: jstr(m, &["channel", "id"]),
        ..Default::default()
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Tag(tag) => {
            let title = match http.get_text(url, &[]).await {
                Ok((_, html)) => next_data(&html).and_then(|d| jstr(&d, &["props", "pageProps", "data", "name"])),
                Err(_) => None,
            };
            let media = microcms(http, &format!("media?limit=999&filters=(tag[contains]{tag})")).await?;
            let entries = media["contents"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|m| {
                    let id = jstr(m, &["id"])?;
                    Some(Entry { url: format!("https://asobichannel.asobistore.jp/watch/{id}"), id: Some(id), title: jstr(m, &["title"]), ..Default::default() })
                })
                .collect();
            Ok(Extracted::Playlist(Playlist {
                id: tag.clone(),
                title: title.unwrap_or(tag),
                extractor: "asobichannel:tag".into(),
                webpage_url: url.to_string(),
                uploader: None,
                entries,
            }))
        }
        Kind::Watch(id) => {
            let meta = microcms(http, &format!("media/{id}")).await.map_err(|e| if e.code == "NOT_FOUND" { ExtractError::unavailable("ASOBI CHANNEL: no such video") } else { e })?;
            let mut m = base_media(&meta);
            let video_type = jstr(&meta, &["contents", "video_type", "0"]);
            let content_id = jstr(&meta, &["contents", "video_id"]).ok_or_else(|| ExtractError::parse("ASOBI CHANNEL: no video id"))?;
            let token = match http.get_json("https://asobichannel-api.asobistore.jp/api/v1/vspf/token", &[]).await {
                Ok(t) => t.as_str().map(str::to_string).ok_or_else(|| ExtractError::parse("ASOBI CHANNEL: no API token"))?,
                Err(e) if e.code == "NOT_FOUND" => {
                    return Err(ExtractError::parse("ASOBI CHANNEL: the site's token endpoint is gone (its player now streams over a protocol dx doesn't speak)"))
                }
                Err(e) => return Err(e),
            };
            let auth = format!("Bearer {token}");
            match video_type.as_deref() {
                Some("VOD") => {
                    let d = http.get_json(&format!("https://survapi.channel.or.jp/proxy/v1/contents/{content_id}/get_by_cuid"), &[("Authorization", &auth)]).await?;
                    let u = jstr(&d, &["ex_content", "streaming_url"]).ok_or_else(|| ExtractError::unavailable("ASOBI CHANNEL: no stream"))?;
                    m.formats.push(Format::hls("hls", &u));
                }
                Some("LIVE") => {
                    let d = http.get_json(&format!("https://survapi.channel.or.jp/ex/events/{content_id}?embed=channel"), &[("Authorization", &auth)]).await?;
                    match jstr(&d, &["data", "Player_type"]).as_deref() {
                        Some("poster") => return Err(ExtractError::unavailable("ASOBI CHANNEL: this live event has not started yet")),
                        Some("player") => {
                            let u = jstr(&d, &["data", "Channel", "Custom_live_url"]).ok_or_else(|| ExtractError::unavailable("ASOBI CHANNEL: no live stream"))?;
                            m.formats.push(Format::hls("hls", &u));
                            m.is_live = Some(true);
                        }
                        t => return Err(ExtractError::parse(format!("ASOBI CHANNEL: unsupported player type {t:?}"))),
                    }
                }
                t => return Err(ExtractError::parse(format!("ASOBI CHANNEL: unexpected video type {t:?}"))),
            }
            Ok(Extracted::Video(m))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls() {
        assert_eq!(kind("https://asobichannel.asobistore.jp/watch/1ypp48qd32p"), Some(Kind::Watch("1ypp48qd32p".into())));
        assert_eq!(kind("https://asobichannel.asobistore.jp/tag/bjhh-nbcja"), Some(Kind::Tag("bjhh-nbcja".into())));
        assert!(!matches("https://asobistore.jp/watch/1"));
    }

    #[test]
    fn metadata() {
        let m = base_media(&json!({"id": "x1", "title": "T", "body": "<p>a</p><p>b</p>", "publishedAt": "2023-10-12T08:10:47.476Z",
            "channel": {"id": "idolmaster", "name": "Idol"}, "contents": {"video_thumb": {"url": "https://i/x.png"}}}));
        assert_eq!(m.title, "T");
        assert_eq!(m.upload_date.as_deref(), Some("20231012"));
        assert_eq!(m.channel_id.as_deref(), Some("idolmaster"));
        assert_eq!(m.description.as_deref(), Some("a\n\nb"));
    }
}
