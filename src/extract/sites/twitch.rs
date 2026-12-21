//! Twitch: past broadcasts (`twitch.tv/videos/<id>`), clips (`clips.twitch.tv/<slug>`, `twitch.tv/<ch>/clip/<slug>`)
//! and live channels (`twitch.tv/<channel>`), through the GraphQL API with the web player's public client id and the
//! signed playback token it issues.

use crate::extract::util::{date_from_unix, enc, host, jnum, jstr, path_parts, query_param, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::{json, Value};

const CLIENT_ID: &str = "kimne78kx3ncx6brgo4mv6wki5h1ko";
const TOKEN_PARAMS: &str = r#"params: {platform: "web", playerBackend: "mediaplayer", playerType: "site"}"#;

#[derive(Debug, PartialEq)]
enum Target {
    Vod(String),
    Clip(String),
    Live(String),
}

const RESERVED: &[&str] = &[
    "directory", "p", "settings", "search", "downloads", "jobs", "turbo", "subscriptions", "inventory", "wallet",
    "drops", "friends", "messages", "videos", "store", "prime", "login", "signup", "u", "moderator", "broadcast",
];

fn safe(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn target(url: &str) -> Option<Target> {
    let h = host(url);
    let p = path_parts(url);
    let t = match h.as_str() {
        "clips.twitch.tv" => Target::Clip(p.first()?.clone()),
        "player.twitch.tv" => {
            if let Some(v) = query_param(url, "video") {
                Target::Vod(v.trim_start_matches('v').to_string())
            } else if let Some(c) = query_param(url, "clip") {
                Target::Clip(c)
            } else {
                Target::Live(query_param(url, "channel")?)
            }
        }
        "twitch.tv" | "go.twitch.tv" => match p.as_slice() {
            [v, id] if v == "videos" => Target::Vod(id.clone()),
            [_, v, id] if v == "v" || v == "video" => Target::Vod(id.clone()),
            [_, c, slug] if c == "clip" => Target::Clip(slug.clone()),
            [ch] if !RESERVED.contains(&ch.to_ascii_lowercase().as_str()) => Target::Live(ch.to_ascii_lowercase()),
            _ => return None,
        },
        _ => return None,
    };
    let ok = match &t {
        Target::Vod(id) => !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()),
        Target::Clip(s) | Target::Live(s) => safe(s),
    };
    ok.then_some(t)
}

pub fn matches(url: &str) -> bool {
    target(url).is_some()
}

async fn gql(http: &Http, query: String) -> Result<Value> {
    let v = http
        .post_raw(
            "https://gql.twitch.tv/gql",
            json!({ "query": query }).to_string(),
            &[("Client-ID", CLIENT_ID), ("Content-Type", "text/plain;charset=UTF-8")],
        )
        .await?;
    if let Some(msg) = v["errors"].as_array().and_then(|e| e.first()).and_then(|e| jstr(e, &["message"])) {
        return Err(ExtractError::parse(format!("Twitch API: {msg}")));
    }
    Ok(v["data"].clone())
}

fn token(t: &Value) -> Result<(String, String)> {
    Ok((
        jstr(t, &["value"]).ok_or_else(|| ExtractError::unavailable("Twitch gave no playback token"))?,
        jstr(t, &["signature"]).unwrap_or_default(),
    ))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match target(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Target::Vod(id) => {
            let d = gql(
                http,
                format!(
                    r#"{{ video(id: "{id}") {{ title description lengthSeconds createdAt viewCount previewThumbnailURL(width: 1280, height: 720) owner {{ login displayName }} }} videoPlaybackAccessToken(id: "{id}", {TOKEN_PARAMS}) {{ value signature }} }}"#
                ),
            )
            .await?;
            let v = &d["video"];
            if v.is_null() {
                return Err(ExtractError::unavailable(format!("Twitch video {id} does not exist or was deleted")));
            }
            let (value, sig) = token(&d["videoPlaybackAccessToken"])?;
            let m3u8 = format!(
                "https://usher.ttvnw.net/vod/{id}.m3u8?allow_source=true&allow_audio_only=true&allow_spectre=true&player=twitchweb&playlist_include_framerate=true&nauth={}&nauthsig={sig}",
                enc(&value)
            );
            let ts = jstr(v, &["createdAt"]).and_then(|t| unix_from_iso(&t));
            Ok(Extracted::Video(Media {
                id: format!("v{id}"),
                title: jstr(v, &["title"]).unwrap_or_else(|| format!("Twitch video {id}")),
                extractor: "twitch:vod".into(),
                webpage_url: format!("https://www.twitch.tv/videos/{id}"),
                uploader: jstr(v, &["owner", "displayName"]),
                uploader_id: jstr(v, &["owner", "login"]),
                description: jstr(v, &["description"]),
                duration: jnum(v, &["lengthSeconds"]),
                view_count: jnum(v, &["viewCount"]).map(|x| x as u64),
                timestamp: ts,
                upload_date: ts.map(date_from_unix),
                thumbnail: jstr(v, &["previewThumbnailURL"]),
                formats: vec![Format::hls("hls", &m3u8)],
                ..Default::default()
            }))
        }
        Target::Clip(slug) => {
            let d = gql(
                http,
                format!(
                    r#"{{ clip(slug: "{slug}") {{ id title durationSeconds createdAt viewCount thumbnailURL broadcaster {{ login displayName }} videoQualities {{ quality frameRate sourceURL }} playbackAccessToken({TOKEN_PARAMS}) {{ value signature }} }} }}"#
                ),
            )
            .await?;
            let c = &d["clip"];
            if c.is_null() {
                return Err(ExtractError::unavailable(format!("Twitch clip {slug} does not exist")));
            }
            let (value, sig) = token(&c["playbackAccessToken"])?;
            let formats: Vec<Format> = c["videoQualities"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|q| {
                    let src = jstr(q, &["sourceURL"])?;
                    let sep = if src.contains('?') { '&' } else { '?' };
                    let mut f = Format::http(
                        &jstr(q, &["quality"]).unwrap_or_else(|| "src".into()),
                        &format!("{src}{sep}sig={sig}&token={}", enc(&value)),
                        "mp4",
                    );
                    f.height = jstr(q, &["quality"]).and_then(|h| h.parse().ok());
                    f.fps = jnum(q, &["frameRate"]);
                    Some(f)
                })
                .collect();
            if formats.is_empty() {
                return Err(ExtractError::unavailable("this Twitch clip has no playable files"));
            }
            let ts = jstr(c, &["createdAt"]).and_then(|t| unix_from_iso(&t));
            Ok(Extracted::Video(Media {
                id: jstr(c, &["id"]).unwrap_or_else(|| slug.clone()),
                title: jstr(c, &["title"]).unwrap_or_else(|| slug.clone()),
                extractor: "twitch:clips".into(),
                webpage_url: format!("https://clips.twitch.tv/{slug}"),
                uploader: jstr(c, &["broadcaster", "displayName"]),
                uploader_id: jstr(c, &["broadcaster", "login"]),
                duration: jnum(c, &["durationSeconds"]),
                view_count: jnum(c, &["viewCount"]).map(|x| x as u64),
                timestamp: ts,
                upload_date: ts.map(date_from_unix),
                thumbnail: jstr(c, &["thumbnailURL"]),
                formats,
                ..Default::default()
            }))
        }
        Target::Live(login) => {
            let d = gql(
                http,
                format!(
                    r#"{{ user(login: "{login}") {{ login displayName description stream {{ id title createdAt viewersCount previewImageURL(width: 1280, height: 720) }} }} streamPlaybackAccessToken(channelName: "{login}", {TOKEN_PARAMS}) {{ value signature }} }}"#
                ),
            )
            .await?;
            let u = &d["user"];
            if u.is_null() {
                return Err(ExtractError::unavailable(format!("there is no Twitch channel {login}")));
            }
            let s = &u["stream"];
            if s.is_null() {
                return Err(ExtractError::unavailable(format!("{login} is not live on Twitch right now")));
            }
            let (value, sig) = token(&d["streamPlaybackAccessToken"])?;
            let m3u8 = format!(
                "https://usher.ttvnw.net/api/channel/hls/{login}.m3u8?allow_source=true&allow_audio_only=true&fast_bread=true&player=twitchweb&playlist_include_framerate=true&sig={sig}&token={}",
                enc(&value)
            );
            let ts = jstr(s, &["createdAt"]).and_then(|t| unix_from_iso(&t));
            Ok(Extracted::Video(Media {
                id: jstr(s, &["id"]).unwrap_or_else(|| login.clone()),
                title: jstr(s, &["title"]).unwrap_or_else(|| format!("{login} live")),
                extractor: "twitch:stream".into(),
                webpage_url: format!("https://www.twitch.tv/{login}"),
                uploader: jstr(u, &["displayName"]),
                uploader_id: Some(login),
                description: jstr(u, &["description"]),
                timestamp: ts,
                upload_date: ts.map(date_from_unix),
                view_count: jnum(s, &["viewersCount"]).map(|x| x as u64),
                thumbnail: jstr(s, &["previewImageURL"]),
                is_live: Some(true),
                formats: vec![Format::hls("hls", &m3u8)],
                ..Default::default()
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{target, Target};

    #[test]
    fn targets() {
        assert_eq!(target("https://www.twitch.tv/videos/6528877"), Some(Target::Vod("6528877".into())));
        assert_eq!(target("http://www.twitch.tv/riotgames/v/6528877?t=5m10s"), Some(Target::Vod("6528877".into())));
        assert_eq!(target("http://player.twitch.tv/?t=5m10s&video=v6528877"), Some(Target::Vod("6528877".into())));
        assert_eq!(target("https://clips.twitch.tv/FaintLightGullWholeWheat"), Some(Target::Clip("FaintLightGullWholeWheat".into())));
        assert_eq!(target("https://www.twitch.tv/x/clip/Abc-Def_1"), Some(Target::Clip("Abc-Def_1".into())));
        assert_eq!(target("https://www.twitch.tv/Shroud"), Some(Target::Live("shroud".into())));
        assert_eq!(target("https://www.twitch.tv/directory"), None);
        assert_eq!(target("https://www.twitch.tv/x/clip/a\"b"), None);
    }
}
