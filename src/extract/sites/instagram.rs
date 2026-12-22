//! Instagram posts and reels (`instagram.com/p/<code>`, `/reel/<code>`, `/tv/<code>`), through the app API with the
//! user's signed-in session from `--cookies`. Instagram serves almost nothing to anonymous clients, so without a
//! session this says so instead of guessing. A carousel with several videos is a playlist.

use crate::extract::util::{date_from_unix, host, jnum, jstr, path_parts, title_from_text};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;

const APP_ID: &str = "936619743392459";

pub fn matches(url: &str) -> bool {
    shortcode(url).is_some() || story(url).is_some() || tag(url).is_some()
}

const ITEM: &str = "#dx-item=";

/// A story link: (user or `highlights`, story or highlight id, the one item a playlist entry names).
fn story(url: &str) -> Option<(String, Option<String>, Option<String>)> {
    if host(url) != "instagram.com" {
        return None;
    }
    let p = path_parts(url);
    match p.as_slice() {
        [s, user, rest @ ..] if s == "stories" => {
            let id = rest.first().filter(|i| !i.is_empty() && i.bytes().all(|b| b.is_ascii_digit())).cloned();
            if user == "highlights" && id.is_none() {
                return None;
            }
            let item = url.split_once(ITEM).map(|(_, i)| i.to_string()).filter(|i| i.bytes().all(|b| b.is_ascii_digit()) && !i.is_empty());
            Some((user.clone(), id, item))
        }
        _ => None,
    }
}

fn tag(url: &str) -> Option<String> {
    if host(url) != "instagram.com" {
        return None;
    }
    let p = path_parts(url);
    match p.as_slice() {
        [e, t, name, ..] if e == "explore" && t == "tags" && !name.is_empty() => Some(name.clone()),
        _ => None,
    }
}

/// The signed-in session's headers for the app API (LOGIN_REQUIRED without a session).
fn api_headers(http: &Http) -> Result<(String, String)> {
    let cookies = http.cookie_header("https://www.instagram.com/").unwrap_or_default();
    if !cookies.contains("sessionid=") {
        return Err(ExtractError::login("Instagram serves this only to signed-in clients; pass --cookies with an instagram.com session (cookies.txt)"));
    }
    let csrf = cookies.split(';').filter_map(|c| c.trim().split_once('=')).find(|(k, _)| *k == "csrftoken").map(|(_, v)| v.to_string()).unwrap_or_default();
    Ok((csrf, cookies))
}

async fn api_get(http: &Http, url: &str) -> Result<Value> {
    let (csrf, _) = api_headers(http)?;
    http.get_json(
        url,
        &[
            ("X-IG-App-ID", APP_ID),
            ("X-ASBD-ID", "359341"),
            ("X-IG-WWW-Claim", "0"),
            ("X-CSRFToken", &csrf),
            ("X-Requested-With", "XMLHttpRequest"),
            ("Origin", "https://www.instagram.com"),
            ("Referer", "https://www.instagram.com/"),
        ],
    )
    .await
    .map_err(|e| if e.code == "HTTP_FORBIDDEN" { ExtractError::login("Instagram refused this session (signed out or rate-limited)") } else { e })
}

fn story_media(it: &Value, user: &str, full_name: Option<String>, page: &str) -> Media {
    let id = jstr(it, &["pk"]).or_else(|| jstr(it, &["id"]).map(|i| i.split('_').next().unwrap_or("").to_string())).unwrap_or_default();
    let ts = jnum(it, &["taken_at"]).map(|t| t as i64);
    Media {
        title: format!("Story by {user}"),
        extractor: "instagram:story".into(),
        webpage_url: page.to_string(),
        uploader: full_name,
        uploader_id: Some(user.to_string()),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jnum(it, &["video_duration"]),
        thumbnail: jstr(it, &["image_versions2", "candidates", "0", "url"]),
        formats: formats_of(it),
        id,
        ..Default::default()
    }
}

/// A user's current story or a highlight: its videos.
async fn extract_story(http: &Http, url: &str, user: &str, id: Option<String>, item: Option<String>) -> Result<Extracted> {
    let reel = if user == "highlights" {
        format!("highlight:{}", id.clone().unwrap_or_default())
    } else {
        let d = api_get(http, &format!("https://i.instagram.com/api/v1/users/web_profile_info/?username={user}")).await?;
        jstr(&d, &["data", "user", "id"]).ok_or_else(|| ExtractError::new("NOT_FOUND", format!("Instagram: no user {user}")))?
    };
    let d = api_get(http, &format!("https://i.instagram.com/api/v1/feed/reels_media/?reel_ids={reel}")).await?;
    let r = &d["reels"][reel.as_str()];
    let items: Vec<&Value> = r["items"].as_array().into_iter().flatten().filter(|it| !formats_of(it).is_empty()).collect();
    if items.is_empty() {
        return Err(ExtractError::unavailable("Instagram: this story has no videos (or has expired)"));
    }
    let owner = jstr(r, &["user", "username"]).unwrap_or_else(|| user.to_string());
    let full = jstr(r, &["user", "full_name"]);
    let base = url.split('#').next().unwrap_or(url).to_string();
    // One item: the one the link names (`/stories/<user>/<id>/` or a playlist entry's `#dx-item=`).
    let want = item.or_else(|| if user == "highlights" { None } else { id.clone() });
    if let Some(w) = want {
        let it = items.iter().find(|it| jstr(it, &["pk"]).as_deref() == Some(w.as_str())).ok_or_else(|| ExtractError::unavailable("Instagram: that story item has expired or is not a video"))?;
        return Ok(Extracted::Video(story_media(it, &owner, full, &base)));
    }
    let title = jstr(r, &["title"]).unwrap_or_else(|| format!("Story by {owner}"));
    Ok(Extracted::Playlist(Playlist {
        id: id.unwrap_or_else(|| reel.clone()),
        title,
        extractor: "instagram:story".into(),
        webpage_url: base.clone(),
        uploader: Some(owner.clone()),
        entries: items
            .iter()
            .map(|it| {
                let m = story_media(it, &owner, full.clone(), &base);
                Entry { url: format!("{base}{ITEM}{}", m.id), id: Some(m.id), title: Some(m.title), duration: m.duration, uploader: m.uploader }
            })
            .collect(),
    }))
}

/// The video posts of a hashtag's page (top and recent).
async fn extract_tag(http: &Http, url: &str, name: &str) -> Result<Extracted> {
    let d = api_get(http, &format!("https://i.instagram.com/api/v1/tags/web_info/?tag_name={}", crate::extract::util::enc(name))).await?;
    let mut medias = Vec::new();
    crate::extract::util::find_values(&d, "media", &mut medias);
    let mut entries: Vec<Entry> = Vec::new();
    for m in medias {
        let is_video = jnum(m, &["media_type"]) == Some(2.0) || m["video_versions"].is_array();
        let Some(code) = jstr(m, &["code"]).filter(|_| is_video) else { continue };
        if entries.iter().any(|e| e.id.as_deref() == Some(code.as_str())) {
            continue;
        }
        entries.push(Entry {
            url: format!("https://www.instagram.com/p/{code}/"),
            title: jstr(m, &["caption", "text"]).and_then(|t| title_from_text(&t, 80)),
            duration: jnum(m, &["video_duration"]),
            uploader: jstr(m, &["user", "username"]),
            id: Some(code),
        });
    }
    Ok(Extracted::Playlist(Playlist {
        id: name.to_string(),
        title: name.to_string(),
        extractor: "instagram:tag".into(),
        webpage_url: url.to_string(),
        uploader: None,
        entries,
    }))
}

fn shortcode(url: &str) -> Option<String> {
    if host(url) != "instagram.com" {
        return None;
    }
    let p = path_parts(url);
    let i = p.iter().position(|s| matches!(s.as_str(), "p" | "reel" | "reels" | "tv"))?;
    p.get(i + 1).filter(|c| c.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')).cloned()
}

/// The numeric media id a shortcode encodes (base 64 over `A-Z a-z 0-9 - _`).
fn media_pk(code: &str) -> Option<u128> {
    const ALPHA: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    // Private posts append 28 more characters; the id is in the first 11.
    let code = &code[..code.len().min(11)];
    code.bytes().try_fold(0u128, |acc, b| Some(acc * 64 + ALPHA.iter().position(|a| *a == b)? as u128))
}

fn formats_of(item: &Value) -> Vec<Format> {
    item["video_versions"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .filter_map(|(i, v)| {
            let mut f = Format::http(&jstr(v, &["id"]).unwrap_or_else(|| format!("v{i}")), &jstr(v, &["url"])?, "mp4");
            f.width = jnum(v, &["width"]).map(|x| x as u32);
            f.height = jnum(v, &["height"]).map(|x| x as u32);
            Some(f)
        })
        .collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some((user, id, item)) = story(url) {
        return extract_story(http, url, &user, id, item).await;
    }
    if let Some(name) = tag(url) {
        return extract_tag(http, url, &name).await;
    }
    let code = shortcode(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let cookies = http.cookie_header("https://www.instagram.com/").unwrap_or_default();
    if !cookies.contains("sessionid=") {
        return Err(ExtractError::login("Instagram serves posts only to signed-in clients; pass --cookies with an instagram.com session (cookies.txt)"));
    }
    let csrf = cookies.split(';').filter_map(|c| c.trim().split_once('=')).find(|(k, _)| *k == "csrftoken").map(|(_, v)| v.to_string()).unwrap_or_default();
    let pk = media_pk(&code).ok_or_else(|| ExtractError::parse("bad Instagram shortcode"))?;
    let d = http
        .get_json(
            &format!("https://i.instagram.com/api/v1/media/{pk}/info/"),
            &[("X-IG-App-ID", APP_ID), ("X-CSRFToken", &csrf), ("X-Requested-With", "XMLHttpRequest"), ("Referer", "https://www.instagram.com/")],
        )
        .await
        .map_err(|e| if e.code == "HTTP_FORBIDDEN" { ExtractError::login("Instagram refused this session (signed out or rate-limited)") } else { e })?;
    let item = d.pointer("/items/0").ok_or_else(|| ExtractError::unavailable("Instagram: post not found or private"))?;
    let caption = jstr(item, &["caption", "text"]).unwrap_or_default();
    let user = jstr(item, &["user", "username"]);
    let ts = jnum(item, &["taken_at"]).map(|t| t as i64);
    let page = format!("https://www.instagram.com/p/{code}/");
    let media_of = |it: &Value, id: String| Media {
        id,
        title: title_from_text(&caption, 80).unwrap_or_else(|| format!("Post by {}", user.clone().unwrap_or_default())),
        extractor: "instagram".into(),
        webpage_url: page.clone(),
        uploader: jstr(item, &["user", "full_name"]).or_else(|| user.clone()),
        uploader_id: user.clone(),
        description: (!caption.is_empty()).then(|| caption.clone()),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jnum(it, &["video_duration"]),
        view_count: jnum(it, &["play_count"]).or_else(|| jnum(it, &["view_count"])).map(|x| x as u64),
        like_count: jnum(item, &["like_count"]).map(|x| x as u64),
        thumbnail: jstr(it, &["image_versions2", "candidates", "0", "url"]),
        formats: formats_of(it),
        ..Default::default()
    };
    let carousel: Vec<&Value> = item["carousel_media"].as_array().map(|a| a.iter().filter(|m| !formats_of(m).is_empty()).collect()).unwrap_or_default();
    if carousel.is_empty() {
        let m = media_of(item, code.clone());
        if m.formats.is_empty() {
            return Err(ExtractError::unavailable("this Instagram post has no video"));
        }
        return Ok(Extracted::Video(m));
    }
    if carousel.len() == 1 {
        return Ok(Extracted::Video(media_of(carousel[0], code.clone())));
    }
    // A playlist whose entries are direct video links (they expire in hours, so download right away).
    Ok(Extracted::Playlist(Playlist {
        id: code.clone(),
        title: title_from_text(&caption, 80).unwrap_or_else(|| code.clone()),
        extractor: "instagram".into(),
        webpage_url: page.clone(),
        uploader: user.clone(),
        entries: carousel
            .iter()
            .enumerate()
            .filter_map(|(i, m)| {
                Some(Entry {
                    url: formats_of(m).into_iter().max_by_key(|f| f.height.unwrap_or(0))?.url,
                    id: Some(format!("{code}_{}", i + 1)),
                    title: Some(format!("{code} {}", i + 1)),
                    duration: jnum(m, &["video_duration"]),
                    uploader: user.clone(),
                })
            })
            .collect(),
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn codes() {
        assert_eq!(super::shortcode("https://www.instagram.com/p/C7xyz_12-a/").as_deref(), Some("C7xyz_12-a"));
        assert_eq!(super::shortcode("https://www.instagram.com/reel/Abc/?igsh=1").as_deref(), Some("Abc"));
        assert_eq!(super::shortcode("https://www.instagram.com/natgeo/"), None);
        // "B" = 1, "BA" = 64.
        assert_eq!(super::media_pk("BA"), Some(64));
    }

    #[test]
    fn stories_and_tags() {
        use super::{story, tag};
        assert_eq!(story("https://www.instagram.com/stories/highlights/18090946048123978/"), Some(("highlights".into(), Some("18090946048123978".into()), None)));
        assert_eq!(story("https://www.instagram.com/stories/fruits_zipper/3570766765028588805/"), Some(("fruits_zipper".into(), Some("3570766765028588805".into()), None)));
        assert_eq!(story("https://www.instagram.com/stories/fruits_zipper"), Some(("fruits_zipper".into(), None, None)));
        assert_eq!(story("https://www.instagram.com/stories/highlights/1/#dx-item=42"), Some(("highlights".into(), Some("1".into()), Some("42".into()))));
        assert_eq!(story("https://www.instagram.com/stories/highlights/"), None);
        assert_eq!(tag("https://instagram.com/explore/tags/lolcats").as_deref(), Some("lolcats"));
        assert!(super::matches("https://instagram.com/explore/tags/lolcats"));
    }
}
