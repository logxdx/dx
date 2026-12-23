//! Nebula (`nebula.tv`, also on watchnebula.com and nebula.app), through its public content API:
//! - a video (`/videos/<slug>`): metadata, and the HLS manifest with a playback token;
//! - a class lesson or a podcast episode (`/<class or podcast>/<episode>`): a lesson plays like a video, a podcast
//!   episode is its Art19 (or other) audio file;
//! - a channel, class or podcast (`/<slug>`), a season (`/<series>/season/<n>`): its videos, lessons or episodes;
//! - the signed-in account's feed (`/myshows`, `/library/latest-videos`).
//!
//! Without a session the playback token is an anonymous one, which plays the videos Nebula offers as free samples;
//! everything else answers `LOGIN_REQUIRED`. A `--cookies` file from a signed-in browser (its `nebula_auth.apiToken`
//! cookie) plays what that account can watch.

use crate::extract::util::{date_from_unix, host, jnum, jstr, path_parts, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Thumbnail};
use serde_json::Value;

const CONTENT: &str = "https://content.api.nebula.app";

#[derive(Debug, PartialEq)]
enum Kind {
    Video(String),
    /// A class lesson or a podcast episode: (collection slug, episode slug).
    Class(String, String),
    Channel(String),
    Season(String, String),
    Subscriptions,
}

fn slug_ok(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || c == '-' || c == '_')
}

fn kind(url: &str) -> Option<Kind> {
    if !matches!(host(url).as_str(), "nebula.tv" | "beta.nebula.tv" | "nebula.app" | "watchnebula.com") {
        return None;
    }
    let p = path_parts(url);
    let p: Vec<&str> = p.iter().map(String::as_str).collect();
    match p.as_slice() {
        ["videos", s, ..] if slug_ok(s) => Some(Kind::Video(s.to_string())),
        ["myshows"] | ["library", "latest-videos"] => Some(Kind::Subscriptions),
        [series, "season", n, ..] if slug_ok(series) && slug_ok(n) => Some(Kind::Season(series.to_string(), n.to_string())),
        [first, ..] if first.starts_with("myshows") || first.starts_with("library") || first.starts_with("videos") => None,
        [c] if slug_ok(c) => Some(Kind::Channel(c.to_string())),
        [c, e] if slug_ok(c) && slug_ok(e) => Some(Kind::Class(c.to_string(), e.to_string())),
        _ => None,
    }
}

#[cfg(test)]
fn slug(url: &str) -> Option<String> {
    match kind(url)? {
        Kind::Video(s) => Some(s),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// The `nebula_auth.apiToken` cookie of a signed-in browser session, if the cookies file has one.
fn api_token(http: &Http) -> Option<String> {
    let c = http.cookie_header("https://nebula.tv/")?;
    c.split("; ").find_map(|kv| kv.strip_prefix("nebula_auth.apiToken=")).map(|v| v.trim_matches('"').to_string()).filter(|v| !v.is_empty())
}

/// A playback/API token: the signed-in account's, or an anonymous one; and whether the session is signed in.
async fn authorize(http: &Http) -> Result<(String, bool)> {
    let signed_in = api_token(http);
    let auth_header = signed_in.as_ref().map(|t| format!("Token {t}"));
    let headers: Vec<(&str, &str)> = auth_header.as_deref().map(|h| vec![("Authorization", h)]).unwrap_or_default();
    let auth = http.post_empty("https://users.api.nebula.app/api/v1/authorization/", &headers).await?;
    let token = jstr(&auth, &["token"]).ok_or_else(|| ExtractError::parse("Nebula: no playback token"))?;
    Ok((token, signed_in.is_some()))
}

/// A content API call with the bearer token (as Nebula's web app makes it).
async fn api(http: &Http, url: &str, token: &str) -> Result<Value> {
    let bearer = format!("Bearer {token}");
    match http.get_json(url, &[("Authorization", &bearer)]).await {
        Err(e) if e.code == "NOT_FOUND" => Err(ExtractError::unavailable("Nebula: no such page")),
        r => r,
    }
}

fn manifest_url(id: &str, token: &str) -> Option<String> {
    let kind = id.split(':').next().filter(|k| !k.is_empty())?;
    Some(format!("{CONTENT}/{kind}s/{id}/manifest.m3u8?token={}&app_version=23.10.0&platform=ios", crate::extract::util::enc(token)))
}

fn thumbnails(v: &Value) -> Vec<Thumbnail> {
    let mut out: Vec<Thumbnail> = v["images"]["thumbnail"]["sources"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| {
            Some(Thumbnail { url: jstr(s, &["src"])?, width: jnum(s, &["width"]).map(|x| x as u32), height: jnum(s, &["height"]).map(|x| x as u32) })
        })
        .collect();
    out.sort_by_key(|t| t.width.unwrap_or(0));
    out
}

/// The part of a Nebula id after its kind (`video_episode:84ed...` -> `84ed...`).
fn bare_id(id: &str) -> String {
    id.split_once(':').map(|(_, b)| b).unwrap_or(id).to_string()
}

/// A playlist entry for a video, lesson or extra (`share_url`, else its app path, else `/videos/<slug>`).
fn entry(v: &Value) -> Option<Entry> {
    let url = jstr(v, &["share_url"])
        .filter(|u| u.starts_with("http"))
        .or_else(|| jstr(v, &["app_path"]).map(|p| format!("https://nebula.tv/{}", p.trim_start_matches('/'))))
        .or_else(|| match (jstr(v, &["class_slug"]), jstr(v, &["slug"])) {
            (Some(c), Some(s)) if v["type"] == "lesson" => Some(format!("https://nebula.tv/{c}/{s}")),
            (_, Some(s)) => Some(format!("https://nebula.tv/videos/{s}")),
            _ => None,
        })?;
    Some(Entry {
        url,
        id: jstr(v, &["id"]).map(|i| bare_id(&i)),
        title: jstr(v, &["title"]),
        duration: jnum(v, &["duration"]),
        uploader: jstr(v, &["channel_title"]),
    })
}

/// Every page of a paginated listing (`results` and a `next` link).
async fn paged(http: &Http, first: String, token: &str, mut each: impl FnMut(&Value)) -> Result<()> {
    let mut next = Some(first);
    for _ in 0..500 {
        let Some(u) = next.take() else { break };
        let d = api(http, &u, token).await?;
        d["results"].as_array().into_iter().flatten().for_each(&mut each);
        next = jstr(&d, &["next"]).filter(|n| n.starts_with("http"));
    }
    Ok(())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let k = kind(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (token, signed_in) = authorize(http).await?;
    match k {
        Kind::Video(slug) => {
            let meta = api(http, &format!("{CONTENT}/content/videos/{slug}"), &token)
                .await
                .map_err(|e| if e.code == "VIDEO_UNAVAILABLE" { ExtractError::unavailable(format!("Nebula: no video {slug}")) } else { e })?;
            video(http, &meta, &slug, &token, signed_in, "nebula:video").await
        }
        Kind::Class(coll, ep) => {
            let meta = api(http, &format!("{CONTENT}/content/{coll}/{ep}/?include=lessons"), &token).await?;
            match meta["type"].as_str() {
                Some("lesson") => video(http, &meta, &ep, &token, signed_in, "nebula:media").await,
                Some("podcast_episode") => podcast_episode(&meta, url, signed_in),
                t => Err(ExtractError::parse(format!("Nebula: unexpected content type {t:?}"))),
            }
        }
        Kind::Channel(c) => {
            let ch = api(http, &format!("{CONTENT}/content/{c}/?include=lessons"), &token).await?;
            let mut entries = Vec::new();
            match ch["type"].as_str() {
                Some("class") => entries.extend(ch["lessons"].as_array().into_iter().flatten().filter_map(entry)),
                Some("podcast_channel") => {
                    let id = jstr(&ch, &["id"]).ok_or_else(|| ExtractError::parse("Nebula: podcast without an id"))?;
                    let first = format!("{CONTENT}/podcast_channels/{id}/podcast_episodes/?ordering=-published_at&premium=true");
                    paged(http, first, &token, |e| {
                        if let Some(u) = jstr(e, &["share_url"]).filter(|u| u.starts_with("http")) {
                            entries.push(Entry { url: u, id: jstr(e, &["id"]).map(|i| bare_id(&i)), title: jstr(e, &["title"]), duration: jnum(e, &["duration"]), ..Default::default() });
                        }
                    })
                    .await?;
                }
                _ => {
                    let id = jstr(&ch, &["id"]).ok_or_else(|| ExtractError::parse("Nebula: channel without an id"))?;
                    let first = format!("{CONTENT}/video_channels/{id}/video_episodes/?ordering=-published_at");
                    paged(http, first, &token, |e| entries.extend(entry(e))).await?;
                }
            }
            Ok(Extracted::Playlist(Playlist {
                id: c.clone(),
                title: jstr(&ch, &["title"]).unwrap_or_else(|| c.clone()),
                extractor: "nebula:channel".into(),
                webpage_url: format!("https://nebula.tv/{c}"),
                uploader: jstr(&ch, &["title"]),
                entries,
            }))
        }
        Kind::Season(series, n) => {
            let d = api(http, &format!("{CONTENT}/content/{series}/season/{n}"), &token).await?;
            Ok(Extracted::Playlist(Playlist {
                id: format!("{series}_{n}"),
                title: jstr(&d, &["title"]).unwrap_or_else(|| format!("{series} season {n}")),
                extractor: "nebula:season".into(),
                webpage_url: format!("https://nebula.tv/{series}/season/{n}"),
                uploader: None,
                entries: season_entries(&d),
            }))
        }
        Kind::Subscriptions => {
            if !signed_in {
                return Err(ExtractError::login("Nebula: your shows need a signed-in session; pass --cookies from a browser signed in to nebula.tv"));
            }
            let mut entries = Vec::new();
            let first = format!("{CONTENT}/video_episodes/?following=true&include=engagement&ordering=-published_at");
            paged(http, first, &token, |e| entries.extend(entry(e))).await?;
            Ok(Extracted::Playlist(Playlist {
                id: "myshows".into(),
                title: "myshows".into(),
                extractor: "nebula:subscriptions".into(),
                webpage_url: "https://nebula.tv/myshows".into(),
                uploader: None,
                entries,
            }))
        }
    }
}

/// A season's episodes, then its extras and trailers (yt-dlp's order).
fn season_entries(d: &Value) -> Vec<Entry> {
    let eps = d["episodes"].as_array().into_iter().flatten().map(|e| &e["video"]).filter(|v| v["id"].is_string());
    let extras = d["extras"].as_array().into_iter().flatten().flat_map(|x| x["items"].as_array().into_iter().flatten()).filter(|v| v["id"].is_string());
    let trailers = d["trailers"].as_array().into_iter().flatten().filter(|v| v["id"].is_string());
    eps.chain(extras).chain(trailers).filter_map(entry).collect()
}

/// A podcast episode: its audio file (Art19's episodes go to dx's Art19 extractor, as yt-dlp does).
fn podcast_episode(meta: &Value, url: &str, signed_in: bool) -> Result<Extracted> {
    let Some(audio) = jstr(meta, &["episode_url"]).filter(|u| u.starts_with("http")) else {
        if meta["premium"].as_bool() == Some(true) && !signed_in {
            return Err(ExtractError::login("Nebula: this episode is for subscribers; pass --cookies from a signed-in browser session"));
        }
        return Err(ExtractError::unavailable("Nebula: this episode has no audio file"));
    };
    if audio.contains("://rss.art19.com/episodes/") || audio.contains("art19.com/shows/") {
        return Ok(Extracted::Url { url: audio });
    }
    let ts = jstr(meta, &["published_at"]).and_then(|t| unix_from_iso(&t));
    let ext = crate::extract::util::url_ext(&audio).unwrap_or_else(|| "mp3".into());
    Ok(Extracted::Video(Media {
        id: jstr(meta, &["id"]).map(|i| bare_id(&i)).unwrap_or_default(),
        title: jstr(meta, &["title"]).unwrap_or_default(),
        extractor: "nebula:media".into(),
        webpage_url: url.to_string(),
        description: jstr(meta, &["description"]),
        channel: jstr(meta, &["channel_title"]),
        channel_id: jstr(meta, &["channel_id"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jnum(meta, &["duration"]),
        formats: vec![Format::http(&ext, &audio, &ext).audio_only(if ext == "mp3" { "mp3" } else { "" })],
        ..Default::default()
    }))
}

/// A video or class lesson: its metadata and HLS manifest.
async fn video(http: &Http, meta: &Value, slug: &str, token: &str, signed_in: bool, extractor: &str) -> Result<Extracted> {
    let id = jstr(meta, &["id"]).ok_or_else(|| ExtractError::parse("Nebula: video without an id"))?;
    let manifest = manifest_url(&id, token).ok_or_else(|| ExtractError::parse("Nebula: bad video id"))?;
    // The manifest link redirects to the CDN copy; its segments are relative to that one.
    let playlist = match http.probe(&manifest, &[]).await {
        Ok((final_url, _, _)) => final_url,
        Err(e) if e.code == "HTTP_FORBIDDEN" => {
            return Err(ExtractError::login(if signed_in {
                "Nebula: this account can't watch this video (is the subscription active?)"
            } else {
                "Nebula: this video is for subscribers; pass --cookies from a signed-in browser session"
            }))
        }
        Err(e) => return Err(e),
    };
    let ts = jstr(meta, &["published_at"]).and_then(|t| unix_from_iso(&t));
    let thumbs = thumbnails(meta);
    let channel_slug = jstr(meta, &["channel_slug"]).or_else(|| jstr(meta, &["class_slug"]));
    let webpage_url = if extractor == "nebula:video" {
        format!("https://nebula.tv/videos/{slug}")
    } else {
        jstr(meta, &["share_url"]).unwrap_or_else(|| format!("https://nebula.tv/{}/{slug}", channel_slug.clone().unwrap_or_default()))
    };
    Ok(Extracted::Video(Media {
        id: bare_id(&id),
        title: jstr(meta, &["title"]).unwrap_or_else(|| slug.to_string()),
        extractor: extractor.into(),
        webpage_url,
        uploader: jstr(meta, &["channel_title"]),
        uploader_id: channel_slug.clone(),
        channel: jstr(meta, &["channel_title"]),
        channel_id: channel_slug,
        description: jstr(meta, &["description"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jnum(meta, &["duration"]),
        thumbnail: thumbs.last().map(|t| t.url.clone()),
        thumbnails: thumbs,
        formats: vec![Format::hls("hls", &playlist)],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn slugs() {
        assert_eq!(slug("https://nebula.tv/videos/that-time-disney-remade-beauty-and-the-beast").as_deref(), Some("that-time-disney-remade-beauty-and-the-beast"));
        assert_eq!(slug("https://watchnebula.com/videos/abc-def").as_deref(), Some("abc-def"));
        assert_eq!(slug("https://beta.nebula.tv/videos/money-episode-1-the-draw").as_deref(), Some("money-episode-1-the-draw"));
        assert_eq!(slug("https://nebula.tv/lindsayellis"), None);
        assert_eq!(slug("https://nebula.tv/videos"), None);
    }

    #[test]
    fn kinds() {
        assert_eq!(kind("https://nebula.tv/lindsayellis"), Some(Kind::Channel("lindsayellis".into())));
        assert_eq!(kind("https://nebula.tv/tom-scott-presents-money/"), Some(Kind::Channel("tom-scott-presents-money".into())));
        assert_eq!(kind("https://nebula.tv/copyright-for-fun-and-profit/14"), Some(Kind::Class("copyright-for-fun-and-profit".into(), "14".into())));
        assert_eq!(
            kind("https://nebula.tv/extremitiespodcast/pyramiden-the-high-arctic-soviet-ghost-town"),
            Some(Kind::Class("extremitiespodcast".into(), "pyramiden-the-high-arctic-soviet-ghost-town".into()))
        );
        assert_eq!(kind("https://nebula.tv/jetlag/season/13-5"), Some(Kind::Season("jetlag".into(), "13-5".into())));
        assert_eq!(kind("https://nebula.tv/myshows"), Some(Kind::Subscriptions));
        assert_eq!(kind("https://nebula.tv/library/latest-videos"), Some(Kind::Subscriptions));
        assert_eq!(kind("https://nebula.tv/library/watch-later"), None);
        assert_eq!(kind("https://nebula.tv/"), None);
        assert_eq!(kind("https://example.com/lindsayellis"), None);
    }

    #[test]
    fn entries() {
        let d = json!({
            "episodes": [{"video": {"id": "video_episode:1", "slug": "jetlag-s15e1", "share_url": "https://nebula.tv/videos/jetlag-s15e1/", "title": "Ep 1"}}],
            "extras": [{"items": [{"id": "video_episode:2", "app_path": "videos/extra"}]}],
            "trailers": [{"id": "video_episode:3", "slug": "trailer"}]
        });
        let e = season_entries(&d);
        assert_eq!(e.len(), 3);
        assert_eq!(e[0].url, "https://nebula.tv/videos/jetlag-s15e1/");
        assert_eq!(e[0].id.as_deref(), Some("1"));
        assert_eq!(e[1].url, "https://nebula.tv/videos/extra");
        assert_eq!(e[2].url, "https://nebula.tv/videos/trailer");
        let lesson = json!({"id": "lesson:x", "type": "lesson", "class_slug": "c", "slug": "4"});
        assert_eq!(entry(&lesson).unwrap().url, "https://nebula.tv/c/4");
    }

    #[test]
    fn manifest() {
        assert_eq!(
            manifest_url("video_episode:84ed544d", "a.b+c").as_deref(),
            Some("https://content.api.nebula.app/video_episodes/video_episode:84ed544d/manifest.m3u8?token=a.b%2Bc&app_version=23.10.0&platform=ios")
        );
    }
}
