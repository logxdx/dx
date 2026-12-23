//! YouNow: a user's live broadcast (`younow.com/<user>`), their moments (`younow.com/<user>/channel`, a playlist) and
//! one moment (`younow.com/<user>/<moment id>/...`). A live broadcast is the HLS playlist YouNow's CDN gives for it;
//! a user who isn't broadcasting answers NOT_LIVE. Broadcasts YouNow serves only over its WebRTC stage (no HLS
//! playlist) answer EXTRACT_FAILED with that reason.

use crate::extract::util::{jnum, jstr, path_parts};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;

const CDN_API: &str = "https://cdn.younow.com/php/api";

#[derive(Debug, PartialEq)]
enum Page {
    Live(String),
    Channel(String),
    Moment(String),
}

/// Site pages that aren't user names.
const RESERVED: &[&str] = &["explore", "settings", "login", "signup", "about", "terms", "privacy", "help", "partners", "search", "api", "php"];

fn page(url: &str) -> Option<Page> {
    let h = crate::extract::util::host(url);
    if h != "younow.com" {
        return None;
    }
    let p = path_parts(url);
    match p.as_slice() {
        [user] if !RESERVED.contains(&user.to_ascii_lowercase().as_str()) => Some(Page::Live(user.clone())),
        [user, c] if c == "channel" => Some(Page::Channel(user.clone())),
        [_, id, ..] if id.chars().all(|c| c.is_ascii_digit()) => Some(Page::Moment(id.clone())),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    page(url).is_some()
}

fn moment(item: &Value) -> Option<Entry> {
    let id = jstr(item, &["momentId"])?;
    Some(Entry {
        url: format!("https://www.younow.com/{}/{id}", jstr(item, &["owner", "name"]).unwrap_or_else(|| "moment".into())),
        title: jstr(item, &["text"]),
        uploader: jstr(item, &["owner", "name"]),
        id: Some(id),
        ..Default::default()
    })
}

fn moment_media(item: &Value, url: &str) -> Result<Media> {
    let id = jstr(item, &["momentId"]).ok_or_else(|| ExtractError::unavailable("YouNow: no such moment"))?;
    let title = jstr(item, &["text"]).unwrap_or_else(|| {
        format!("YouNow {}", jstr(item, &["momentType"]).or_else(|| jstr(item, &["titleType"])).unwrap_or_else(|| "moment".into()))
    });
    Ok(Media {
        formats: vec![Format::hls("hls", &format!("https://hls.younow.com/momentsplaylists/live/{id}/{id}.m3u8"))],
        id,
        title,
        extractor: "YouNowMoment".into(),
        webpage_url: url.to_string(),
        view_count: jnum(item, &["views"]).map(|n| n as u64),
        like_count: jnum(item, &["likes"]).map(|n| n as u64),
        uploader: jstr(item, &["owner", "name"]),
        uploader_id: jstr(item, &["owner", "userId"]),
        ..Default::default()
    })
}

async fn info(http: &Http, user: &str) -> Result<Value> {
    let v = http.get_json(&format!("https://api.younow.com/php/api/broadcast/info/curId=0/user={user}"), &[]).await?;
    match jnum(&v, &["errorCode"]).map(|n| n as i64) {
        Some(0) => Ok(v),
        Some(102) => Err(ExtractError::unavailable(format!("YouNow: no user named {user}"))),
        _ if v.get("userId").is_some() => Err(ExtractError::new("NOT_LIVE", format!("YouNow: {user} is not live now"))),
        _ => Err(ExtractError::unavailable(format!("YouNow: {}", jstr(&v, &["errorMsg"]).unwrap_or_else(|| "unknown error".into())))),
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match page(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Page::Live(user) => {
            let d = info(http, &user).await?;
            let broadcast = jstr(&d, &["broadcastId"]).ok_or_else(|| ExtractError::new("NOT_LIVE", format!("YouNow: {user} is not live now")))?;
            let channel = jstr(&d, &["userId"]).unwrap_or_default();
            let path = format!("{CDN_API}/broadcast/videoPath/hls=1/broadcastId={broadcast}/channelId={channel}");
            let (final_url, body) = http.get_text(&path, &[]).await?;
            if !body.trim_start().starts_with("#EXTM3U") {
                return Err(ExtractError::parse(
                    "YouNow: this broadcast is only served over YouNow's WebRTC stage, not as an HLS playlist dx can record",
                ));
            }
            let name = jstr(&d, &["user", "profileUrlString"]).unwrap_or_else(|| user.clone());
            Ok(Extracted::Video(Media {
                id: name.clone(),
                title: jstr(&d, &["title"]).map(|t| format!("{name} - {t}")).unwrap_or_else(|| name.clone()),
                extractor: "YouNowLive".into(),
                webpage_url: url.to_string(),
                uploader: Some(name),
                uploader_id: Some(channel),
                view_count: jnum(&d, &["viewers"]).map(|n| n as u64),
                like_count: jnum(&d, &["likes"]).map(|n| n as u64),
                tags: d["tags"].as_array().into_iter().flatten().filter_map(|t| t.as_str().map(str::to_string)).collect(),
                is_live: Some(true),
                formats: vec![Format::hls("hls", &final_url)],
                ..Default::default()
            }))
        }
        Page::Moment(id) => {
            let v = http.get_json(&format!("{CDN_API}/moment/fetch/id={id}"), &[]).await?;
            Ok(Extracted::Video(moment_media(&v["item"], url)?))
        }
        Page::Channel(user) => {
            let v = http.get_json(&format!("https://api.younow.com/php/api/broadcast/info/curId=0/user={user}"), &[]).await?;
            let channel = jstr(&v, &["userId"]).ok_or_else(|| ExtractError::unavailable(format!("YouNow: no user named {user}")))?;
            let mut entries = Vec::new();
            let mut before = 0i64;
            for _ in 0..100 {
                let page = http.get_json(&format!("{CDN_API}/moment/profile/channelId={channel}/createdBefore={before}/records=20"), &[]).await?;
                let items = page["items"].as_array().cloned().unwrap_or_default();
                if items.is_empty() {
                    break;
                }
                let mut next = None;
                for item in &items {
                    match jstr(item, &["type"]).as_deref() {
                        Some("moment") => entries.extend(moment(item)),
                        Some("collection") => {
                            for mid in item["momentsIds"].as_array().into_iter().flatten() {
                                let mid = mid.as_str().map(str::to_string).or_else(|| mid.as_i64().map(|n| n.to_string()));
                                if let Some(mid) = mid {
                                    entries.push(Entry { url: format!("https://www.younow.com/{user}/{mid}"), id: Some(mid), uploader: Some(user.clone()), ..Default::default() });
                                }
                            }
                        }
                        _ => {}
                    }
                    next = jnum(item, &["created"]).map(|n| n as i64);
                }
                match next {
                    Some(n) if n != before => before = n,
                    _ => break,
                }
            }
            Ok(Extracted::Playlist(Playlist { id: channel, title: format!("{user} moments"), extractor: "YouNowChannel".into(), webpage_url: url.to_string(), uploader: Some(user), entries }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(page("https://www.younow.com/AmandaPadeezy"), Some(Page::Live("AmandaPadeezy".into())));
        assert_eq!(page("https://www.younow.com/its_Kateee_/channel"), Some(Page::Channel("its_Kateee_".into())));
        assert_eq!(page("https://www.younow.com/GABO.../20712117/36319236/3b316doc/m"), Some(Page::Moment("20712117".into())));
        assert!(page("https://www.younow.com/explore").is_none());
        assert!(page("https://www.younow.com/").is_none());
    }

    #[test]
    fn moments() {
        let item = serde_json::json!({"momentId": 20712117, "text": null, "momentType": "capture", "views": 3, "owner": {"name": "GABO...", "userId": 35917228}});
        let m = moment_media(&item, "https://u").unwrap();
        assert_eq!((m.id.as_str(), m.title.as_str()), ("20712117", "YouNow capture"));
        assert_eq!(m.formats[0].url, "https://hls.younow.com/momentsplaylists/live/20712117/20712117.m3u8");
        assert_eq!(m.uploader_id.as_deref(), Some("35917228"));
    }
}
