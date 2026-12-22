//! Threads posts (`threads.com/@user/post/<code>`, `threads.net/...`, `threads.com/t/<code>`). The public post page,
//! asked for the way a browser navigates to it, carries the post in its JSON (`video_versions`, `carousel_media`). A
//! carousel with several videos is a playlist.

use crate::extract::util::{date_from_unix, host, jnum, jstr, path_parts, title_from_text};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use regex::Regex;
use serde_json::Value;

pub fn matches(url: &str) -> bool {
    shortcode(url).is_some()
}

fn shortcode(url: &str) -> Option<String> {
    if !matches!(host(url).as_str(), "threads.com" | "threads.net") {
        return None;
    }
    let p = path_parts(url);
    let code = match p.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        [user, "post", code, ..] if user.starts_with('@') => code.to_string(),
        ["t", code, ..] => code.to_string(),
        _ => return None,
    };
    (code.len() >= 8 && code.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')).then_some(code)
}

/// The post with this shortcode, from the page's JSON blocks.
fn find_post(html: &str, code: &str) -> Option<Value> {
    let re = Regex::new(r#"(?s)<script type="application/json"[^>]*>(.*?)</script>"#).ok()?;
    fn walk<'a>(v: &'a Value, code: &str) -> Option<&'a Value> {
        match v {
            Value::Object(m) => {
                if m.get("code").and_then(Value::as_str) == Some(code)
                    && (m.contains_key("video_versions") || m.contains_key("carousel_media") || m.contains_key("image_versions2"))
                {
                    return Some(v);
                }
                m.values().find_map(|x| walk(x, code))
            }
            Value::Array(a) => a.iter().find_map(|x| walk(x, code)),
            _ => None,
        }
    }
    let found = re
        .captures_iter(html)
        .filter(|c| c[1].contains(code))
        .filter_map(|c| serde_json::from_str::<Value>(&c[1]).ok())
        .find_map(|j| walk(&j, code).cloned());
    found
}

fn formats_of(item: &Value) -> Vec<Format> {
    let mut out: Vec<Format> = Vec::new();
    for v in item["video_versions"].as_array().into_iter().flatten() {
        let Some(u) = jstr(v, &["url"]) else { continue };
        if out.iter().any(|f| f.url == u) {
            continue;
        }
        let id = jstr(v, &["type"]).unwrap_or_else(|| out.len().to_string());
        let mut f = Format::http(&id, &u, "mp4");
        f.width = jnum(v, &["width"]).or_else(|| jnum(item, &["original_width"])).map(|x| x as u32);
        f.height = jnum(v, &["height"]).or_else(|| jnum(item, &["original_height"])).map(|x| x as u32);
        if item["has_audio"].as_bool() == Some(false) {
            f.acodec = Some("none".into());
        }
        out.push(f);
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let code = shortcode(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let which = url.split_once("#dx-item=").and_then(|(_, n)| n.parse::<usize>().ok());
    let page_url = url.split('#').next().unwrap_or(url).replace("threads.net/", "threads.com/");
    let (_, html) = http
        .get_text(
            &page_url,
            &[
                ("Accept", "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8"),
                ("Sec-Fetch-Mode", "navigate"),
                ("Sec-Fetch-Site", "none"),
                ("Sec-Fetch-Dest", "document"),
                ("Sec-Fetch-User", "?1"),
                ("Upgrade-Insecure-Requests", "1"),
            ],
        )
        .await?;
    let post = find_post(&html, &code).ok_or_else(|| ExtractError::unavailable("Threads didn't show this post (removed, private, or for signed-in users only)"))?;
    let items: Vec<&Value> = match post["carousel_media"].as_array() {
        Some(c) => c.iter().filter(|m| !formats_of(m).is_empty()).collect(),
        None if !formats_of(&post).is_empty() => vec![&post],
        None => vec![],
    };
    if items.is_empty() {
        return Err(ExtractError::unavailable("this Threads post has no video"));
    }
    let text = jstr(&post, &["caption", "text"]).unwrap_or_default();
    let username = jstr(&post, &["user", "username"]);
    let ts = jnum(&post, &["taken_at"]).map(|t| t as i64);
    let title = format!(
        "{} - {}",
        username.clone().unwrap_or_else(|| "Threads".into()),
        title_from_text(&text, 80).unwrap_or_else(|| format!("post {code}"))
    );
    let many = items.len() > 1;
    let one = |m: &Value, n: usize| Media {
        id: if many { format!("{code}_{n}") } else { code.clone() },
        title: title.clone(),
        extractor: "threads".into(),
        webpage_url: page_url.clone(),
        uploader: username.clone(),
        uploader_id: jstr(&post, &["user", "pk"]),
        description: (!text.is_empty()).then(|| text.clone()),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jnum(m, &["video_duration"]),
        like_count: jnum(&post, &["like_count"]).map(|x| x as u64),
        thumbnail: jstr(m, &["image_versions2", "candidates", "0", "url"]),
        formats: formats_of(m),
        ..Default::default()
    };
    if let Some(n) = which {
        let m = items.get(n.saturating_sub(1)).ok_or_else(|| ExtractError::unavailable(format!("this post has no video {n}")))?;
        return Ok(Extracted::Video(one(m, n)));
    }
    if !many {
        return Ok(Extracted::Video(one(items[0], 1)));
    }
    Ok(Extracted::Playlist(Playlist {
        id: code.clone(),
        title,
        extractor: "threads".into(),
        webpage_url: page_url.clone(),
        uploader: username.clone(),
        entries: (1..=items.len())
            .map(|n| Entry { url: format!("{page_url}#dx-item={n}"), id: Some(format!("{code}_{n}")), ..Default::default() })
            .collect(),
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn codes_and_posts() {
        assert_eq!(super::shortcode("https://www.threads.com/@threads/post/DhGO_xADtWU").as_deref(), Some("DhGO_xADtWU"));
        assert_eq!(super::shortcode("https://www.threads.net/@threads/post/DhGO_xADtWU?xmt=1").as_deref(), Some("DhGO_xADtWU"));
        assert_eq!(super::shortcode("https://www.threads.com/@threads"), None);
        let html = r#"<script type="application/json">{"a":[{"code":"Other12345","video_versions":[]},{"code":"DhGO_xADtWU","has_audio":true,"original_width":1080,"original_height":1920,"video_versions":[{"type":101,"url":"https://v/a.mp4"},{"type":102,"url":"https://v/a.mp4"},{"type":103,"url":"https://v/b.mp4","width":720,"height":1280}]}]}</script>"#;
        let post = super::find_post(html, "DhGO_xADtWU").unwrap();
        let f = super::formats_of(&post);
        assert_eq!(f.len(), 2);
        assert_eq!((f[0].height, f[1].height), (Some(1920), Some(1280)));
    }
}
