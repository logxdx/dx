//! Tumblr video and audio posts (`<blog>.tumblr.com/post/<id>`, `tumblr.com/<blog>/<id>`), through the web app's
//! API with the public token its pages carry. Videos Tumblr hosts are read directly; a post of a YouTube, Vimeo, ...
//! video is handed to that extractor. Several media in one post make a playlist.

use crate::extract::util::{date_from_unix, host, jnum, jstr, ju64, path_parts, title_from_text};
use crate::extract::{ExtractError, Extracted, Entry, Format, Http, Media, Playlist, Result};
use regex::Regex;
use serde_json::Value;
use std::sync::{Mutex, OnceLock};

const RESERVED: &[&str] = &["dashboard", "explore", "tagged", "search", "settings", "login", "register", "blog", "likes", "following", "inbox", "new", "communities", "about"];

pub fn matches(url: &str) -> bool {
    post(url).is_some()
}

/// (blog, post id).
fn post(url: &str) -> Option<(String, String)> {
    let h = host(url);
    let p = path_parts(url);
    let num = |s: &String| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
    if h == "tumblr.com" {
        return match p.as_slice() {
            [blog, id, ..] if !RESERVED.contains(&blog.as_str()) && num(id) => Some((blog.clone(), id.clone())),
            _ => None,
        };
    }
    let blog = h.strip_suffix(".tumblr.com")?;
    match p.as_slice() {
        [k, id, ..] if (k == "post" || k == "video") && num(id) => Some((blog.to_string(), id.clone())),
        [k, _, id, ..] if k == "video" && num(id) => Some((blog.to_string(), id.clone())),
        _ => None,
    }
}

fn token_cache() -> &'static Mutex<Option<String>> {
    static C: OnceLock<Mutex<Option<String>>> = OnceLock::new();
    C.get_or_init(Default::default)
}

/// The API token every tumblr.com page embeds for the web app.
async fn token(http: &Http) -> Result<String> {
    if let Some(t) = token_cache().lock().unwrap().clone() {
        return Ok(t);
    }
    let (_, html) = http.get_text("https://www.tumblr.com/login", &[]).await?;
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#""API_TOKEN":\s*"(\w+)""#).unwrap());
    let t = re.captures(&html).map(|c| c[1].to_string()).ok_or_else(|| ExtractError::parse("Tumblr: no API token in the page"))?;
    *token_cache().lock().unwrap() = Some(t.clone());
    Ok(t)
}

enum Item {
    File(Format),
    Link(String),
}

/// The media blocks of a post (the original post's, for a reblog).
fn items(el: &Value) -> Vec<Item> {
    let trail = el.pointer("/trail/0/content").and_then(Value::as_array).cloned().unwrap_or_default();
    let own = el["content"].as_array().cloned().unwrap_or_default();
    let mut out = Vec::new();
    for b in trail.iter().chain(own.iter()) {
        let kind = jstr(b, &["type"]).unwrap_or_default();
        if kind != "video" && kind != "audio" {
            continue;
        }
        let provider = jstr(b, &["provider"]).unwrap_or_else(|| "tumblr".into());
        let media = if b["media"].is_array() { b["media"][0].clone() } else { b["media"].clone() };
        if provider == "tumblr" {
            let Some(u) = jstr(&media, &["url"]) else { continue };
            let ext = crate::extract::util::url_ext(&u).unwrap_or_else(|| if kind == "audio" { "mp3".into() } else { "mp4".into() });
            let mut f = Format::http(&kind, &u, &ext);
            f.width = ju64(&media, &["width"]).map(|x| x as u32);
            f.height = ju64(&media, &["height"]).map(|x| x as u32);
            if kind == "audio" {
                f = f.audio_only(if ext == "mp3" { "mp3" } else { "unknown" });
            }
            out.push(Item::File(f));
        } else if let Some(u) = jstr(b, &["url"]).or_else(|| jstr(&media, &["url"])) {
            out.push(Item::Link(u));
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (blog, id) = post(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let tok = token(http).await?;
    let auth = format!("Bearer {tok}");
    let (status, d) = http
        .get_json_status(&format!("https://www.tumblr.com/api/v2/blog/{blog}/posts/{id}/permalink"), &[("Authorization", &auth), ("Accept", "application/json")])
        .await?;
    if status == 401 || status == 403 {
        return Err(ExtractError::login("Tumblr shows this post only to signed-in viewers (pass --cookies)"));
    }
    let el = d.pointer("/response/timeline/elements/0").filter(|e| e.is_object()).ok_or_else(|| ExtractError::unavailable("Tumblr: post not found"))?;
    let found = items(el);
    let text = el
        .pointer("/trail/0/content")
        .or(el.get("content"))
        .and_then(Value::as_array)
        .map(|a| a.iter().filter(|b| jstr(b, &["type"]).as_deref() == Some("text")).filter_map(|b| jstr(b, &["text"])).collect::<Vec<_>>().join("\n\n"))
        .filter(|t| !t.is_empty());
    let title = jstr(el, &["summary"]).and_then(|s| title_from_text(&s, 100)).or_else(|| text.as_deref().and_then(|t| title_from_text(t, 100))).unwrap_or_else(|| format!("{blog} {id}"));
    let ts = el.pointer("/trail/0/post/timestamp").and_then(|t| t.as_i64()).or_else(|| jnum(el, &["timestamp"]).map(|t| t as i64));
    let uploader = jstr(el, &["reblogged_root_name"]).or_else(|| jstr(el, &["blog_name"]));
    let make = |f: Format, n: usize| Media {
        id: if n == 0 { id.clone() } else { format!("{id}-{n}") },
        title: title.clone(),
        extractor: "tumblr".into(),
        webpage_url: format!("https://www.tumblr.com/{blog}/{id}"),
        description: text.clone(),
        uploader: uploader.clone(),
        uploader_id: uploader.clone(),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        like_count: ju64(el, &["like_count"]),
        tags: el["tags"].as_array().map(|a| a.iter().filter_map(|t| t.as_str().map(str::to_string)).collect()).unwrap_or_default(),
        age_limit: el.get("is_nsfw").and_then(Value::as_bool).map(|n| if n { 18 } else { 0 }),
        thumbnail: None,
        formats: vec![f],
        ..Default::default()
    };
    let mut found = found;
    match found.len() {
        0 => Err(ExtractError::unavailable("this Tumblr post has no video or audio")),
        1 => Ok(match found.remove(0) {
            Item::File(f) => Extracted::Video(make(f, 0)),
            Item::Link(u) => Extracted::Url { url: u },
        }),
        _ => Ok(Extracted::Playlist(Playlist {
            id: id.clone(),
            title,
            extractor: "tumblr".into(),
            webpage_url: format!("https://www.tumblr.com/{blog}/{id}"),
            uploader: uploader.clone(),
            entries: found
                .into_iter()
                .map(|i| match i {
                    Item::File(f) => Entry { url: f.url, ..Default::default() },
                    Item::Link(u) => Entry { url: u, ..Default::default() },
                })
                .collect(),
        })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn posts_and_blocks() {
        assert_eq!(post("https://maskofthedragon.tumblr.com/post/626907179849564160/mona-talking"), Some(("maskofthedragon".into(), "626907179849564160".into())));
        assert_eq!(post("https://www.tumblr.com/autumnsister/765162750456578048?source=share"), Some(("autumnsister".into(), "765162750456578048".into())));
        assert_eq!(post("https://www.tumblr.com/tagged/cats"), None);
        assert_eq!(post("https://staff.tumblr.com/"), None);
        let el = serde_json::json!({"content":[{"type":"text","text":"hi"},
            {"type":"video","provider":"tumblr","media":{"url":"https://va.media.tumblr.com/a_720.mp4","width":1920,"height":1080}},
            {"type":"video","provider":"youtube","url":"https://www.youtube.com/watch?v=dQw4w9WgXcQ"}]});
        let it = items(&el);
        assert_eq!(it.len(), 2);
        assert!(matches!(&it[0], Item::File(f) if f.height == Some(1080)));
        assert!(matches!(&it[1], Item::Link(u) if u.contains("dQw4w9WgXcQ")));
    }
}
