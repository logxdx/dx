//! Instagram posts and reels (`instagram.com/p/<code>`, `/reel/<code>`, `/tv/<code>`), through the app API with the
//! user's signed-in session from `--cookies`. Instagram serves almost nothing to anonymous clients, so without a
//! session this says so instead of guessing. A carousel with several videos is a playlist.

use crate::extract::util::{date_from_unix, host, jnum, jstr, path_parts, title_from_text};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;

const APP_ID: &str = "936619743392459";

pub fn matches(url: &str) -> bool {
    shortcode(url).is_some()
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
}
