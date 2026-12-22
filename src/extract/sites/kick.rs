//! Kick: live channels (`kick.com/<channel>`), past broadcasts (`kick.com/<channel>/videos/<uuid>`), clips, and a
//! channel's broadcast and clip lists (`kick.com/<channel>/videos`, `/clips`); clips
//! (`kick.com/<channel>/clips/clip_...`, `kick.com/<channel>?clip=clip_...`), through the web app's public API.
//! Subscriber-only broadcasts answer LOGIN_REQUIRED; a Cloudflare check answers BLOCKED.

use crate::extract::util::{date_from_unix, host, jnum, jstr, ju64, path_parts, query_param, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};
use serde_json::{json, Value};

const RESERVED: &[&str] = &["video", "videos", "categories", "category", "search", "auth", "following", "browse", "dashboard", "terms-of-service", "privacy-policy", "community-guidelines", "api", "clips"];

#[derive(Debug, PartialEq)]
enum Target {
    Live(String),
    Vod(String),
    Clip(String),
    /// A channel's past broadcasts (`kick.com/<channel>/videos`, `?sort=views`).
    Videos(String),
    /// A channel's clips (`kick.com/<channel>/clips`, `?sort=view|date&range=day|week|month|all`).
    Clips(String),
}

/// The channel's id and display name.
async fn creator(http: &Http, slug: &str) -> Result<(String, Option<String>)> {
    let d = http.get_json(&format!("https://kick.com/api/v2/channels/{slug}"), &accept()).await?;
    let id = jstr(&d, &["id"]).ok_or_else(|| ExtractError::unavailable(format!("Kick: channel {slug} not found")))?;
    Ok((id, jstr(&d, &["user", "username"])))
}

async fn channel_list(http: &Http, url: &str, slug: &str, clips: bool) -> Result<Extracted> {
    let (cid, name) = creator(http, slug).await?;
    let who = name.clone().unwrap_or_else(|| slug.to_string());
    let mut entries = Vec::new();
    let title;
    if clips {
        let sort = query_param(url, "sort").filter(|s| s == "view" || s == "date").unwrap_or_else(|| "view".into());
        let range = query_param(url, "range").filter(|r| matches!(r.as_str(), "day" | "week" | "month" | "all")).unwrap_or_else(|| "week".into());
        let range_label = match range.as_str() {
            "day" => "Last Day",
            "month" => "Last Month",
            "all" => "All Time",
            _ => "Last Week",
        };
        title = format!("{who} - Clips sorted by {} ({range_label})", if sort == "view" { "Views" } else { "Date" });
        let api_sort = if sort == "view" { "views" } else { "date" };
        let mut cursor: Option<String> = None;
        for _ in 0..100 {
            let mut api = format!("https://web.kick.com/api/v1/channels/{cid}/clips?sort={api_sort}&time={range}");
            if let Some(c) = &cursor {
                api.push_str(&format!("&cursor={}", crate::extract::util::enc(c)));
            }
            let d = http.get_json(&api, &accept()).await?;
            for c in d["data"]["clips"].as_array().into_iter().flatten() {
                let Some(id) = jstr(c, &["id"]) else { continue };
                entries.push(crate::extract::Entry {
                    url: format!("https://kick.com/{slug}/clips/{id}"),
                    id: Some(id),
                    title: jstr(c, &["title"]),
                    duration: jnum(c, &["duration"]),
                    uploader: jstr(c, &["channel", "username"]),
                });
            }
            cursor = jstr(&d, &["data", "cursor"]);
            if cursor.is_none() {
                break;
            }
        }
    } else {
        let by_views = query_param(url, "sort").as_deref() == Some("views");
        title = format!("{who} - Videos sorted by {}", if by_views { "Views" } else { "Date" });
        let d = http.get_json(&format!("https://web.kick.com/api/v1/channels/{cid}/videos"), &accept()).await?;
        let mut list = d["data"].as_array().cloned().unwrap_or_default();
        if by_views {
            list.sort_by_key(|v| std::cmp::Reverse(ju64(v, &["viewer_count"]).unwrap_or(0)));
        }
        entries = list
            .iter()
            .filter_map(|v| {
                let id = jstr(v, &["id"])?;
                Some(crate::extract::Entry {
                    url: format!("https://kick.com/{slug}/videos/{id}"),
                    id: Some(id),
                    title: jstr(v, &["title"]),
                    duration: jnum(v, &["duration"]).map(|d| if d > 1_000_000.0 { d / 1000.0 } else { d }),
                    uploader: jstr(v, &["channel", "username"]),
                })
            })
            .collect();
    }
    Ok(Extracted::Playlist(crate::extract::Playlist {
        id: slug.to_string(),
        title,
        extractor: if clips { "kick:clips" } else { "kick:videos" }.into(),
        webpage_url: url.to_string(),
        uploader: name,
        entries,
    }))
}

pub fn matches(url: &str) -> bool {
    target(url).is_some()
}

fn target(url: &str) -> Option<Target> {
    if host(url) != "kick.com" {
        return None;
    }
    if let Some(c) = query_param(url, "clip").filter(|c| c.starts_with("clip_")) {
        return Some(Target::Clip(c));
    }
    let p = path_parts(url);
    let slug_ok = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') && !RESERVED.contains(&s.to_ascii_lowercase().as_str());
    match p.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        [ch, "videos", id] if slug_ok(ch) && id.len() == 36 => Some(Target::Vod(id.to_string())),
        [ch, "clips", id] if slug_ok(ch) && id.starts_with("clip_") => Some(Target::Clip(id.to_string())),
        ["video", id] if id.len() == 36 => Some(Target::Vod(id.to_string())),
        [ch, "videos"] if slug_ok(ch) => Some(Target::Videos(ch.to_ascii_lowercase())),
        [ch, "clips"] if slug_ok(ch) => Some(Target::Clips(ch.to_ascii_lowercase())),
        [ch] if slug_ok(ch) => Some(Target::Live(ch.to_ascii_lowercase())),
        _ => None,
    }
}

fn accept() -> [(&'static str, &'static str); 1] {
    [("Accept", "application/json")]
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match target(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Target::Videos(slug) => channel_list(http, url, &slug, false).await,
        Target::Clips(slug) => channel_list(http, url, &slug, true).await,
        Target::Clip(id) => {
            let (status, d) = http.get_json_status(&format!("https://kick.com/api/v2/clips/{id}"), &accept()).await?;
            let mut c = d["clip"].clone();
            if status >= 400 || !c.is_object() {
                // The web app's v1 API knows clips the v2 one answers "Clip not found" for.
                let (s1, d1) = http.get_json_status(&format!("https://web.kick.com/api/v1/clips/{id}"), &accept()).await?;
                if s1 >= 400 || !d1["data"].is_object() {
                    return Err(ExtractError::unavailable(format!("Kick: {}", jstr(&d, &["message"]).unwrap_or_else(|| "clip not found".into()))));
                }
                c = d1["data"].clone();
            }
            let c = &c;
            let src = jstr(c, &["playback_url"])
                .or_else(|| jstr(c, &["clip_url"]))
                .or_else(|| jstr(c, &["video_url"]))
                .ok_or_else(|| ExtractError::unavailable("Kick: clip without a video"))?;
            let f = if src.contains(".m3u8") { Format::hls("hls", &src) } else { Format::http("http", &src, "mp4") };
            let ts = jstr(c, &["created_at"]).and_then(|t| unix_from_iso(&t));
            Ok(Extracted::Video(Media {
                id: id.clone(),
                title: jstr(c, &["title"]).unwrap_or_else(|| id.clone()),
                extractor: "kick:clip".into(),
                webpage_url: format!("https://kick.com/{}/clips/{id}", jstr(c, &["channel", "slug"]).unwrap_or_default()),
                uploader: jstr(c, &["channel", "username"]),
                uploader_id: jstr(c, &["channel", "slug"]),
                channel: jstr(c, &["channel", "username"]),
                channel_id: jstr(c, &["channel", "id"]),
                duration: jnum(c, &["duration"]),
                timestamp: ts,
                upload_date: ts.map(date_from_unix),
                view_count: ju64(c, &["views"]).or_else(|| ju64(c, &["view_count"])).or_else(|| ju64(c, &["views_count"])),
                like_count: ju64(c, &["likes"]).or_else(|| ju64(c, &["likes_count"])),
                age_limit: c.get("is_mature").and_then(Value::as_bool).map(|m| if m { 18 } else { 0 }),
                thumbnail: jstr(c, &["thumbnail_url"]),
                formats: vec![f],
                ..Default::default()
            }))
        }
        Target::Vod(id) => {
            let body = json!({"video_player": {"player": {}}, "video_session": {}, "user_session": {"non_personalised_ads": true}});
            let d = http
                .post_json(&format!("https://web.kick.com/api/v1/stream/{id}/playback"), &body, &accept())
                .await
                .map_err(|e| if e.code == "NOT_FOUND" { ExtractError::unavailable("Kick: video not found or removed") } else { e })?;
            if let Some(t) = jstr(&d, &["data", "type"]) {
                return Err(ExtractError::unavailable(format!("Kick: {t}: {}", jstr(&d, &["data", "details"]).unwrap_or_default())));
            }
            let s = &d["video_session"];
            let Some(m3u8) = jstr(&d, &["playback_url", "vod"]) else {
                return Err(ExtractError::login("Kick: this broadcast is for channel subscribers (pass --cookies)"));
            };
            if jstr(s, &["video_encryption_type"]).is_some_and(|e| e != "NONE") {
                return Err(ExtractError::drm("Kick"));
            }
            // The channel's video list has the start time and thumbnail.
            let mut meta = Value::Null;
            if let Some(cid) = jstr(s, &["creator_id"]) {
                if let Ok(list) = http.get_json(&format!("https://web.kick.com/api/v1/channels/{cid}/videos"), &accept()).await {
                    meta = list["data"].as_array().and_then(|a| a.iter().find(|v| jstr(v, &["id"]).as_deref() == Some(id.as_str()))).cloned().unwrap_or(Value::Null);
                }
            }
            let ts = jstr(&meta, &["start_time"]).and_then(|t| unix_from_iso(&t));
            let thumb = jstr(&meta, &["thumbnail", "src"]);
            Ok(Extracted::Video(Media {
                id: id.clone(),
                title: jstr(s, &["video_title"]).or_else(|| jstr(&meta, &["title"])).unwrap_or_else(|| id.clone()),
                extractor: "kick:vod".into(),
                webpage_url: format!("https://kick.com/{}/videos/{id}", jstr(&meta, &["channel", "slug"]).unwrap_or_else(|| "video".into())),
                uploader: jstr(s, &["video_series"]).or_else(|| jstr(&meta, &["channel", "username"])),
                uploader_id: jstr(&meta, &["channel", "slug"]),
                channel_id: jstr(s, &["creator_id"]),
                duration: jnum(s, &["video_duration"]).or_else(|| jnum(&meta, &["duration"])),
                timestamp: ts,
                upload_date: ts.map(date_from_unix),
                age_limit: meta.get("is_mature").and_then(Value::as_bool).map(|m| if m { 18 } else { 0 }),
                thumbnails: thumb.clone().map(|url| vec![Thumbnail { url, width: None, height: None }]).unwrap_or_default(),
                thumbnail: thumb,
                formats: vec![Format::hls("hls", &m3u8)],
                ..Default::default()
            }))
        }
        Target::Live(slug) => {
            let d = http.get_json(&format!("https://kick.com/api/v2/channels/{slug}"), &accept()).await?;
            let live = &d["livestream"];
            if !live.is_object() {
                return Err(ExtractError::new("NOT_LIVE", format!("Kick: {slug} is not live now")));
            }
            let m3u8 = jstr(&d, &["playback_url"]).ok_or_else(|| ExtractError::unavailable("Kick: no stream link"))?;
            let ts = jstr(live, &["created_at"]).and_then(|t| unix_from_iso(&t));
            Ok(Extracted::Video(Media {
                id: jstr(live, &["id"]).unwrap_or_else(|| slug.clone()),
                title: jstr(live, &["session_title"]).unwrap_or_else(|| format!("{slug} live")),
                extractor: "kick:live".into(),
                webpage_url: format!("https://kick.com/{slug}"),
                uploader: jstr(&d, &["user", "username"]),
                uploader_id: Some(slug.clone()),
                channel_id: jstr(&d, &["id"]),
                timestamp: ts,
                upload_date: ts.map(date_from_unix),
                is_live: Some(true),
                age_limit: live.get("is_mature").and_then(Value::as_bool).map(|m| if m { 18 } else { 0 }),
                thumbnail: jstr(live, &["thumbnail", "url"]),
                formats: vec![Format::hls("hls", &m3u8)],
                ..Default::default()
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets() {
        assert_eq!(target("https://kick.com/xqc/videos/01a0251f-ef48-702d-9289-d66922da0e84"), Some(Target::Vod("01a0251f-ef48-702d-9289-d66922da0e84".into())));
        assert_eq!(target("https://kick.com/spreen/clips/clip_01J8RGZRKHXHXXKJEHGRM932A5"), Some(Target::Clip("clip_01J8RGZRKHXHXXKJEHGRM932A5".into())));
        assert_eq!(target("https://kick.com/mxddy?clip=clip_01GYXVB5Y8PWAPWCWMSBCFB05X"), Some(Target::Clip("clip_01GYXVB5Y8PWAPWCWMSBCFB05X".into())));
        assert_eq!(target("https://kick.com/Coringa"), Some(Target::Live("coringa".into())));
        assert_eq!(target("https://kick.com/categories"), None);
        assert_eq!(target("https://kick.com/xqc/videos"), Some(Target::Videos("xqc".into())));
        assert_eq!(target("https://kick.com/xqc/videos?sort=views"), Some(Target::Videos("xqc".into())));
        assert_eq!(target("https://kick.com/xqc/clips?sort=date&range=day"), Some(Target::Clips("xqc".into())));
        assert_eq!(target("https://kick.com/categories/videos"), None);
    }
}
