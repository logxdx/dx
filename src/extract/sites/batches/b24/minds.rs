//! Minds: a video or a post (`minds.com/media/<id>`, `minds.com/newsfeed/<id>`, `minds.com/archive/view/<id>`; a post
//! that shares a link hands that link on), a channel's videos (`minds.com/<user>`) and a group's videos
//! (`minds.com/groups/profile/<id>`).

use super::common::clean_html;
use crate::extract::util::{date_from_unix, enc, host, jnum, jstr, ju64, path_parts};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;

const PAGE: usize = 150;

#[derive(Debug, PartialEq)]
enum Kind {
    Entity(String),
    Channel(String),
    Group(String),
}

/// First path segments of minds.com that are site pages rather than channels.
const NOT_CHANNELS: &[&str] = &[
    "newsfeed", "media", "api", "archive", "groups", "about", "login", "register", "discovery", "search", "settings",
    "wallet", "plus", "pro", "boost", "help", "p", "notifications", "explore", "canary", "content-policy", "mobile",
    "nodes", "upgrades", "token", "rewards", "analytics", "channels", "blog", "network", "memberships", "supermind",
    "affiliates", "chat", "static", "icon", "fs", "assets", "", "privacy", "terms", "jobs", "branding", "donate",
];

fn digits(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_digit())
}

fn kind(url: &str) -> Option<Kind> {
    if host(url) != "minds.com" {
        return None;
    }
    let p = path_parts(url);
    let p: Vec<&str> = p.iter().map(String::as_str).collect();
    match p.as_slice() {
        ["media" | "newsfeed", id, ..] if digits(id) => Some(Kind::Entity(id.to_string())),
        ["archive", "view", id, ..] if digits(id) => Some(Kind::Entity(id.to_string())),
        ["groups", "profile", id, ..] if digits(id) => Some(Kind::Group(id.to_string())),
        [user, ..] if !NOT_CHANNELS.contains(user) && user.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '-' || c == '.') => {
            Some(Kind::Channel(user.to_string()))
        }
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn api_headers(http: &Http) -> Vec<(String, String)> {
    let mut h = vec![("Referer".to_string(), "https://www.minds.com/".to_string())];
    // The site's double-submit CSRF token, when --cookies carry one.
    if let Some(t) = http
        .cookie_header("https://www.minds.com/api/")
        .and_then(|c| c.split(';').map(str::trim).find_map(|kv| kv.strip_prefix("XSRF-TOKEN=")).map(str::to_string))
    {
        h.push(("X-XSRF-TOKEN".to_string(), t));
    }
    h
}

async fn call(http: &Http, path: &str) -> Result<Value> {
    let h = api_headers(http);
    let h: Vec<(&str, &str)> = h.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let (status, v) = http.get_json_status(&format!("https://www.minds.com/api/{path}"), &h).await?;
    if v["status"].as_str() == Some("error") || status >= 400 {
        let msg = jstr(&v, &["message"]).unwrap_or_else(|| format!("HTTP {status}"));
        return Err(match status {
            401 | 403 => ExtractError::login(format!("Minds: {msg} (try --cookies)")),
            404 => ExtractError::unavailable(format!("Minds: {msg}")),
            _ => ExtractError::new("EXTRACTOR_FAILED", format!("Minds: {msg}")),
        });
    }
    Ok(v)
}

/// One entity by guid (the v2 entities endpoint; the v1 one sits behind a firewall rule for non-browsers).
async fn entity(http: &Http, id: &str) -> Result<Value> {
    for urn in ["entity", "activity"] {
        let v = call(http, &format!("v2/entities/?urns={}", enc(&format!("urn:{urn}:{id}")))).await?;
        if let Some(e) = v["entities"].as_array().and_then(|a| a.first()).filter(|e| e.is_object()) {
            return Ok(e.clone());
        }
    }
    Err(ExtractError::unavailable("Minds: no such post or video"))
}

fn formats(video: &Value, entity: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    for s in video["sources"].as_array().into_iter().flatten() {
        let Some(src) = jstr(s, &["src"]) else { continue };
        let label = jstr(s, &["label"]).unwrap_or_else(|| format!("f{}", out.len()));
        let ext = jstr(s, &["type"]).and_then(|t| t.rsplit('/').next().map(str::to_string)).unwrap_or_else(|| "mp4".into());
        let mut f = Format::http(&label, &src, &ext);
        f.height = ju64(s, &["size"]).map(|n| n as u32);
        out.push(f);
    }
    if out.is_empty() {
        // `src`: {"360.mp4": url, "720.mp4": url}
        if let Some(m) = entity["src"].as_object() {
            for (k, v) in m {
                let Some(u) = v.as_str().filter(|u| u.starts_with("http")) else { continue };
                let (h, ext) = k.split_once('.').unwrap_or((k.as_str(), "mp4"));
                let mut f = Format::http(&format!("{h}p"), u, ext);
                f.height = h.parse().ok();
                out.push(f);
            }
        }
    }
    out.sort_by_key(|f| f.height.unwrap_or(0));
    out
}

fn media(video_id: &str, video: &Value, ent: &Value) -> Media {
    let e = if video["entity"].is_object() { &video["entity"] } else { ent };
    let owner = &e["ownerObj"];
    let ts = jnum(e, &["time_created"]).map(|t| t as i64);
    let tags = match &e["tags"] {
        Value::String(s) if !s.is_empty() => vec![s.clone()],
        Value::Array(a) => a.iter().filter_map(|t| t.as_str().map(str::to_string)).collect(),
        _ => Vec::new(),
    };
    Media {
        id: video_id.to_string(),
        title: jstr(e, &["title"]).unwrap_or_else(|| video_id.to_string()),
        extractor: "minds".into(),
        webpage_url: format!("https://www.minds.com/media/{video_id}"),
        description: jstr(e, &["description"]).map(|d| clean_html(&d)).filter(|d| !d.is_empty()),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        uploader: jstr(owner, &["name"]).map(|s| s.trim().to_string()),
        uploader_id: jstr(owner, &["username"]),
        view_count: ju64(e, &["play:count"]),
        like_count: ju64(e, &["thumbs:up:count"]),
        thumbnail: jstr(video, &["poster"]).or_else(|| jstr(e, &["thumbnail_src"])),
        tags,
        formats: formats(video, e),
        ..Default::default()
    }
}

async fn feed(http: &Http, guid: &str) -> Result<Vec<Entry>> {
    let mut entries = Vec::new();
    let mut from: Option<String> = None;
    for _ in 0..100 {
        let mut path = format!("v2/feeds/container/{guid}/videos?limit={PAGE}&sync=1");
        if let Some(f) = &from {
            path.push_str(&format!("&from_timestamp={}", enc(f)));
        }
        let d = call(http, &path).await?;
        let list = d["entities"].as_array().cloned().unwrap_or_default();
        for e in &list {
            let Some(g) = jstr(e, &["guid"]) else { continue };
            entries.push(Entry {
                url: format!("https://www.minds.com/newsfeed/{g}"),
                title: jstr(e, &["entity", "title"]).or_else(|| jstr(e, &["entity", "message"])).map(|t| t.chars().take(100).collect()),
                id: Some(g),
                ..Default::default()
            });
        }
        from = jstr(&d, &["load-next"]);
        if from.is_none() || list.len() < PAGE {
            break;
        }
    }
    Ok(entries)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Entity(id) => {
            let mut ent = entity(http, &id).await?;
            let mut video_id = id.clone();
            if ent["type"].as_str() == Some("activity") {
                if ent["custom_type"].as_str() == Some("video") {
                    // Newer posts carry the video's guid in `custom_data` (their `entity_guid` is the post itself).
                    video_id = jstr(&ent, &["custom_data", "guid"]).or_else(|| jstr(&ent, &["entity_guid"])).ok_or_else(|| ExtractError::parse("Minds: video post without a video id"))?;
                    ent = entity(http, &video_id).await.unwrap_or(ent);
                } else if let Some(u) = jstr(&ent, &["perma_url"]).filter(|u| u.starts_with("http")) {
                    return Ok(Extracted::Url { url: u });
                } else if let Some(g) = jstr(&ent, &["remind_object", "guid"]).filter(|g| *g != id) {
                    return Ok(Extracted::Url { url: format!("https://www.minds.com/newsfeed/{g}") });
                } else {
                    return Err(ExtractError::unavailable("Minds: there's no video in this post"));
                }
            } else if ent["subtype"].as_str() != Some("video") {
                return Err(ExtractError::unavailable("Minds: this is not a video"));
            }
            // 1080p and WebM are only in the player's sources list; the entity's `src` is the fallback.
            let video = call(http, &format!("v2/media/video/{video_id}")).await.unwrap_or(Value::Null);
            let m = media(&video_id, &video, &ent);
            if m.formats.is_empty() {
                return Err(ExtractError::unavailable("Minds: this video has no playable file"));
            }
            Ok(Extracted::Video(m))
        }
        Kind::Channel(user) => {
            let c = call(http, &format!("v1/channel/{}", enc(&user))).await?;
            let c = &c["channel"];
            let guid = jstr(c, &["guid"]).ok_or_else(|| ExtractError::unavailable("Minds: no such channel"))?;
            Ok(Extracted::Playlist(Playlist {
                id: user.clone(),
                title: jstr(c, &["name"]).map(|s| s.trim().to_string()).unwrap_or_else(|| user.clone()),
                extractor: "minds:channel".into(),
                webpage_url: format!("https://www.minds.com/{user}"),
                uploader: jstr(c, &["name"]),
                entries: feed(http, &guid).await?,
            }))
        }
        Kind::Group(id) => {
            let g = call(http, &format!("v1/groups/group/{id}")).await?;
            let g = &g["group"];
            let guid = jstr(g, &["guid"]).unwrap_or_else(|| id.clone());
            Ok(Extracted::Playlist(Playlist {
                id: id.clone(),
                title: jstr(g, &["name"]).map(|s| s.trim().to_string()).unwrap_or_else(|| id.clone()),
                extractor: "minds:group".into(),
                webpage_url: format!("https://www.minds.com/groups/profile/{id}"),
                uploader: None,
                entries: feed(http, &guid).await?,
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(kind("https://www.minds.com/media/100000000000086822"), Some(Kind::Entity("100000000000086822".into())));
        assert_eq!(kind("https://www.minds.com/newsfeed/798025111988506624"), Some(Kind::Entity("798025111988506624".into())));
        assert_eq!(kind("https://www.minds.com/archive/view/715172106794442752"), Some(Kind::Entity("715172106794442752".into())));
        assert_eq!(kind("https://www.minds.com/ottman"), Some(Kind::Channel("ottman".into())));
        assert_eq!(kind("https://www.minds.com/groups/profile/785582576369672204/feed/videos"), Some(Kind::Group("785582576369672204".into())));
        assert_eq!(kind("https://www.minds.com/"), None);
        assert_eq!(kind("https://www.minds.com/api/v1/x"), None);
        assert_eq!(kind("https://www.minds.com/login"), None);
    }

    #[test]
    fn parse() {
        let ent = serde_json::json!({"title": "Minds intro sequence", "time_created": "1369404826", "tags": "animation",
            "ownerObj": {"name": "Bill Ottman", "username": "ottman"},
            "src": {"720.mp4": "https://x/720.mp4", "360.mp4": "https://x/360.mp4"}});
        let m = media("1", &Value::Null, &ent);
        assert_eq!(m.formats.len(), 2);
        assert_eq!(m.formats[1].height, Some(720));
        assert_eq!(m.upload_date.as_deref(), Some("20130524"));
        assert_eq!(m.tags, vec!["animation".to_string()]);
        let v = serde_json::json!({"sources": [{"src": "https://x/a.mp4", "label": "1080p", "size": 1080, "type": "video/mp4"}]});
        assert_eq!(media("1", &v, &ent).formats[0].format_id, "1080p");
    }
}
