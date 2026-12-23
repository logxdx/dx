//! Niconico Channel Plus (`nicochannel.jp`): a video or live (`/<channel>/video/<sm...>`, `/<channel>/live/<sm...>`)
//! through the fan-club API (its base read from the portal settings), with an HLS link signed by a playback session;
//! a channel's videos (`/<channel>/videos[?tag=&sort=&vodType=]`) and live archives (`/<channel>/lives`) as
//! playlists. Members-only videos need the member's sign-in (`--cookies`): LOGIN_REQUIRED.

use super::common::{media, post_any_status, rx, unified_timestamp};
use crate::extract::util::{date_from_unix, jstr, ju64, query_param};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Playlist, Result};
use serde_json::{json, Value};

const SITE: &str = "https://nicochannel.jp";

#[derive(Debug, PartialEq)]
enum Kind {
    Video { channel: String, code: String },
    Videos(String),
    Lives(String),
}

fn kind(url: &str) -> Option<Kind> {
    if let Some(c) = rx(r"^https?://nicochannel\.jp/([\w.-]+)/(?:video|live)/(sm\w+)").captures(url) {
        return Some(Kind::Video { channel: c[1].to_string(), code: c[2].to_string() });
    }
    let c = rx(r"^https?://nicochannel\.jp/([a-z\d._-]+)/(videos|lives)(?:[?#/]|$)").captures(url)?;
    Some(if &c[2] == "videos" { Kind::Videos(c[1].to_string()) } else { Kind::Lives(c[1].to_string()) })
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

struct Api {
    base: String,
    site_id: String,
}

impl Api {
    async fn get(&self, http: &Http, path: &str) -> Result<Value> {
        http.get_json(&format!("{}/{path}", self.base), &[("fc_use_device", "null"), ("fc_site_id", &self.site_id), ("Origin", SITE), ("Referer", "https://nicochannel.jp/")])
            .await
    }
}

/// The API base and the channel's fan-club site id.
async fn api_for(http: &Http, channel: &str) -> Result<(Api, String)> {
    let base = http
        .get_json(&format!("{SITE}/site/portal/settings.json"), &[])
        .await
        .ok()
        .and_then(|s| jstr(&s, &["api_base_url"]))
        .unwrap_or_else(|| "https://api.nicochannel.jp/fc".into());
    let mut api = Api { base, site_id: "1".into() };
    let list = api.get(http, "content_providers/channels").await?;
    let domain = format!("{SITE}/{channel}");
    let id = list["data"]["content_providers"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|c| jstr(c, &["domain"]).as_deref() == Some(&domain))
        .and_then(|c| jstr(c, &["id"]))
        .ok_or_else(|| ExtractError::unavailable(format!("Niconico Channel Plus: channel {channel} does not exist")))?;
    api.site_id = id.clone();
    Ok((api, id))
}

async fn channel_name(http: &Http, api: &Api, site: &str) -> Option<String> {
    let v = api.get(http, &format!("fanclub_sites/{site}/page_base_info")).await.ok()?;
    jstr(&v, &["data", "fanclub_site", "fanclub_site_name"])
}

/// (is live now, payload of the session request) for a video page; an error for an upcoming or ended live.
fn live_state(d: &Value) -> Result<(bool, Value)> {
    let finished = d["live_finished_at"].is_string();
    match d["type"].as_str() {
        Some("vod") => Ok((false, json!({}))),
        Some("live") => {
            if !d["live_started_at"].is_string() {
                let when = jstr(d, &["live_scheduled_start_at"]).map(|t| format!(" (starts {t} UTC)")).unwrap_or_default();
                return Err(ExtractError::new("NOT_LIVE", format!("Niconico Channel Plus: this live event has not started yet{when}")));
            }
            if !finished {
                return Ok((true, json!({})));
            }
            let dvr = d["video"]["allow_dvr_flg"].as_bool() == Some(true) && d["video"]["convert_to_vod_flg"].as_bool() == Some(true);
            if !dvr {
                return Err(ExtractError::unavailable("Niconico Channel Plus: the live has ended and has no archive"));
            }
            Ok((false, json!({"broadcast_type": "dvr"})))
        }
        other => Err(ExtractError::parse(format!("Niconico Channel Plus: unknown video type {other:?}"))),
    }
}

async fn video(http: &Http, url: &str, channel: &str, code: &str) -> Result<Extracted> {
    let (api, site) = api_for(http, channel).await?;
    let page = api.get(http, &format!("video_pages/{code}")).await.map_err(|e| match e.code {
        "NOT_FOUND" | "HTTP_STATUS" => ExtractError::unavailable("Niconico Channel Plus: no such video"),
        _ => e,
    })?;
    let d = &page["data"]["video_page"];
    let (live, payload) = live_state(d)?;
    let (status, s) = post_any_status(
        http,
        &format!("{}/video_pages/{code}/session_ids", api.base),
        &[],
        Some(&payload),
        &[("fc_use_device", "null"), ("fc_site_id", &api.site_id), ("Origin", SITE), ("Referer", "https://nicochannel.jp/")],
    )
    .await?;
    let session = jstr(&s, &["data", "session_id"]).ok_or_else(|| {
        if (400..500).contains(&status) {
            ExtractError::login("Niconico Channel Plus: this video is for members (sign in, then use --cookies)")
        } else {
            ExtractError::parse(format!("Niconico Channel Plus: no playback session (HTTP {status})"))
        }
    })?;
    let auth_url = jstr(d, &["video_stream", "authenticated_url"]).ok_or_else(|| ExtractError::unavailable("Niconico Channel Plus: no stream"))?;
    let title = jstr(d, &["title"]).unwrap_or_else(|| code.to_string());
    let mut m = media("NiconicoChannelPlus", code, &title, url);
    m.formats = vec![Format::hls("hls", &auth_url.replace("{session_id}", &session))];
    m.is_live = Some(live);
    m.channel = channel_name(http, &api, &site).await;
    m.channel_id = Some(channel.to_string());
    m.description = jstr(d, &["description"]);
    m.timestamp = jstr(d, &["released_at"]).and_then(|t| unified_timestamp(&t));
    m.upload_date = m.timestamp.map(date_from_unix);
    m.duration = ju64(d, &["active_video_filename", "length"]).map(|x| x as f64);
    m.tags = d["video_tags"].as_array().into_iter().flatten().filter_map(|t| jstr(t, &["tag"])).collect();
    if let Ok(u) = api.get(http, &format!("fanclub_sites/{site}/user_info")).await {
        m.age_limit = ju64(&u, &["data", "fanclub_site", "content_provider", "age_limit"]).map(|a| a as u32);
    }
    Ok(Extracted::Video(m))
}

async fn listing(http: &Http, url: &str, channel: &str, lives: bool) -> Result<Extracted> {
    let (api, site) = api_for(http, channel).await?;
    let name = channel_name(http, &api, &site).await;
    let (path, query) = if lives {
        (format!("fanclub_sites/{site}/live_pages"), "live_type=4".to_string())
    } else {
        let mut q = format!(
            "sort={}&vod_type={}",
            query_param(url, "sort").unwrap_or_else(|| "-released_at".into()),
            query_param(url, "vodType").unwrap_or_else(|| "0".into())
        );
        if let Some(t) = query_param(url, "tag") {
            q.push_str(&format!("&tag={}", crate::extract::util::enc(&t)));
        }
        // The web app now lists a channel's videos through the v2 endpoint (the v1 one yt-dlp used answers 404).
        (format!("v2/fanclub_sites/{site}/video_pages"), q)
    };
    let mut entries = Vec::new();
    for page in 1..=500 {
        let r = api.get(http, &format!("{path}?{query}&page={page}&per_page=12")).await?;
        let list = r["data"]["video_pages"]["list"].as_array().cloned().unwrap_or_default();
        if list.is_empty() {
            break;
        }
        for v in &list {
            let Some(code) = jstr(v, &["content_code"]) else { continue };
            entries.push(Entry { url: format!("{SITE}/{channel}/video/{code}"), id: Some(code), title: jstr(v, &["title"]), ..Default::default() });
        }
        if list.len() < 12 {
            break;
        }
    }
    let suffix = if lives { "lives" } else { "videos" };
    Ok(Extracted::Playlist(Playlist {
        id: format!("{channel}-{suffix}"),
        title: format!("{}-{suffix}", name.unwrap_or_else(|| channel.to_string())),
        extractor: format!("NiconicoChannelPlus:channel:{suffix}"),
        webpage_url: url.into(),
        uploader: None,
        entries,
    }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Video { channel, code } => video(http, url, &channel, &code).await,
        Kind::Videos(c) => listing(http, url, &c, false).await,
        Kind::Lives(c) => listing(http, url, &c, true).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_states() {
        assert_eq!(
            kind("https://nicochannel.jp/kaorin/video/smsDd8EdFLcVZk9yyAhD6H7H"),
            Some(Kind::Video { channel: "kaorin".into(), code: "smsDd8EdFLcVZk9yyAhD6H7H".into() })
        );
        assert_eq!(kind("https://nicochannel.jp/testman/videos?tag=x&vodType=1"), Some(Kind::Videos("testman".into())));
        assert_eq!(kind("https://nicochannel.jp/testman/lives"), Some(Kind::Lives("testman".into())));
        assert!(kind("https://nicochannel.jp/testman").is_none());
        assert_eq!(live_state(&json!({"type": "vod"})).unwrap().0, false);
        assert_eq!(live_state(&json!({"type": "live"})).unwrap_err().code, "NOT_LIVE");
        assert_eq!(live_state(&json!({"type": "live", "live_started_at": "x"})).unwrap().0, true);
        let dvr = json!({"type": "live", "live_started_at": "x", "live_finished_at": "y", "video": {"allow_dvr_flg": true, "convert_to_vod_flg": true}});
        assert_eq!(live_state(&dvr).unwrap().1, json!({"broadcast_type": "dvr"}));
        assert_eq!(unified_timestamp("2022-01-05 05:24:36"), Some(1641360276));
    }
}
