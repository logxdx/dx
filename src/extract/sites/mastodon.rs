//! Mastodon posts on any instance (`<host>/@user/<id>`, `/@user@remote/<id>`, `/users/<user>/statuses/<id>`,
//! `/web/statuses/<id>`), and the servers that speak its API (Pleroma, Akkoma: `/notice/<id>`), through the public
//! `/api/v1/statuses/<id>`. The video, GIF or audio attachments are the media; a post with several is a playlist.
//! Like PeerTube, it is recognised by the link's shape; a host that turns out not to answer the API goes on to
//! `generic`.

use crate::extract::util::{date_from_unix, html_unescape, jnum, jstr, path_parts, title_from_text, unix_from_iso, url_ext};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use regex::Regex;
use serde_json::Value;

/// The error code for "this host is not a Mastodon server": the caller goes on to `generic`.
pub const NOT_MASTODON: &str = "NOT_MASTODON";

pub fn matches(url: &str) -> bool {
    status_ref(url).is_some()
}

/// (origin, status id, which attachment for `#dx-item=N`).
fn status_ref(url: &str) -> Option<(String, String, Option<usize>)> {
    let u = url::Url::parse(url).ok()?;
    if !matches!(u.scheme(), "http" | "https") {
        return None;
    }
    let origin = format!("{}://{}", u.scheme(), u.host_str()?);
    let p = path_parts(url);
    let p: Vec<&str> = p.iter().map(String::as_str).collect();
    let id = match p.as_slice() {
        [user, id] if user.starts_with('@') && user.len() > 1 => *id,
        ["web", user, id] if user.starts_with('@') => *id,
        ["users", _, "statuses", id] | ["web", "statuses", id] => *id,
        ["notice", id] => *id,
        _ => return None,
    };
    // Mastodon ids are numbers (snowflakes); Pleroma's are 18-character base62 flakes.
    let numeric = id.len() >= 6 && id.len() <= 20 && id.bytes().all(|b| b.is_ascii_digit());
    let flake = p[0] == "notice" && id.len() >= 10 && id.len() <= 32 && id.bytes().all(|b| b.is_ascii_alphanumeric());
    if !(numeric || flake) {
        return None;
    }
    let item = u.fragment().and_then(|f| f.strip_prefix("dx-item=")).and_then(|n| n.parse().ok());
    Some((origin, id.to_string(), item))
}

/// The post's text without its HTML.
fn plain_text(html: &str) -> String {
    let br = Regex::new(r"(?i)<br\s*/?>|</p>\s*<p>").expect("valid regex");
    let tags = Regex::new(r"<[^>]+>").expect("valid regex");
    html_unescape(&tags.replace_all(&br.replace_all(html, "\n"), "")).trim().to_string()
}

fn formats_of(a: &Value) -> Vec<Format> {
    let kind = a["type"].as_str().unwrap_or("");
    if !matches!(kind, "video" | "gifv" | "audio") {
        return vec![];
    }
    let mut out = Vec::new();
    for (id, key) in [("original", "url"), ("remote", "remote_url")] {
        let Some(u) = jstr(a, &[key]) else { continue };
        if out.iter().any(|f: &Format| f.url == u) {
            continue;
        }
        let ext = url_ext(&u).unwrap_or_else(|| if kind == "audio" { "mp3".into() } else { "mp4".into() });
        let mut f = Format::http(id, &u, &ext);
        let o = &a["meta"]["original"];
        f.width = jnum(o, &["width"]).map(|x| x as u32);
        f.height = jnum(o, &["height"]).map(|x| x as u32);
        f.fps = o["frame_rate"].as_str().and_then(|r| {
            let (n, d) = r.split_once('/')?;
            Some(n.parse::<f64>().ok()? / d.parse::<f64>().ok()?)
        });
        f.tbr = jnum(o, &["bitrate"]).map(|b| b / 1000.0);
        if kind == "audio" {
            f = f.audio_only(&ext);
        } else if kind == "gifv" {
            f.acodec = Some("none".into());
        }
        // The copy on this server first; the original server's may be gone or slower.
        f.preference = Some(if id == "original" { 0 } else { -1 });
        out.push(f);
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (origin, id, item) = status_ref(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let api = format!("{origin}/api/v1/statuses/{id}");
    let (status, d) = match http.get_json_status(&api, &[("Accept", "application/json")]).await {
        Ok(x) => x,
        Err(e) if e.code == "EXTRACT_FAILED" || e.code == "HTTP_STATUS" => return Err(ExtractError::new(NOT_MASTODON, e.message)),
        Err(e) => return Err(e),
    };
    match status {
        200 => {}
        401 | 403 => return Err(ExtractError::login(format!("{origin} shows this post only to signed-in users"))),
        404 if d.get("error").is_some() => return Err(ExtractError::new("NOT_FOUND", "this post was deleted, or is not public")),
        _ => return Err(ExtractError::new(NOT_MASTODON, format!("{api} answered {status}"))),
    }
    if d.get("id").is_none() || d.get("media_attachments").is_none() {
        return Err(ExtractError::new(NOT_MASTODON, format!("{api} is not a Mastodon status")));
    }
    // A boost shows someone else's post.
    let post = if d["reblog"].is_object() { &d["reblog"] } else { &d };
    let page = jstr(post, &["url"]).unwrap_or_else(|| url.split('#').next().unwrap_or(url).to_string());
    let text = plain_text(post["content"].as_str().unwrap_or(""));
    let account = &post["account"];
    let uploader = jstr(account, &["display_name"]).filter(|s| !s.is_empty()).or_else(|| jstr(account, &["username"]));
    let uploader_id = jstr(account, &["acct"]);
    let ts = jstr(post, &["created_at"]).and_then(|t| unix_from_iso(&t));
    let media: Vec<&Value> = post["media_attachments"].as_array().into_iter().flatten().filter(|a| !formats_of(a).is_empty()).collect();
    if media.is_empty() {
        if let Some(link) = jstr(post, &["card", "url"]).filter(|_| post["card"]["type"] == "video") {
            return Ok(Extracted::Url { url: link });
        }
        return Err(ExtractError::unavailable("this post has no video or audio"));
    }
    let base_title = title_from_text(&text, 80).unwrap_or_else(|| format!("post {}", jstr(post, &["id"]).unwrap_or(id.clone())));
    let one = |a: &Value, n: usize| Media {
        id: if media.len() > 1 { format!("{id}_{n}") } else { id.clone() },
        title: match jstr(a, &["description"]).filter(|d| media.len() > 1 && !d.is_empty()) {
            Some(alt) => title_from_text(&alt, 80).unwrap_or_else(|| base_title.clone()),
            None => base_title.clone(),
        },
        extractor: "mastodon".into(),
        webpage_url: page.clone(),
        uploader: uploader.clone(),
        uploader_id: uploader_id.clone(),
        description: (!text.is_empty()).then(|| text.clone()),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jnum(a, &["meta", "original", "duration"]),
        like_count: post["favourites_count"].as_u64(),
        thumbnail: jstr(a, &["preview_url"]),
        formats: formats_of(a),
        ..Default::default()
    };
    if let Some(n) = item {
        let a = media.get(n.saturating_sub(1)).ok_or_else(|| ExtractError::unavailable(format!("this post has no media {n}")))?;
        return Ok(Extracted::Video(one(a, n)));
    }
    if media.len() == 1 {
        return Ok(Extracted::Video(one(media[0], 1)));
    }
    let local = url.split('#').next().unwrap_or(url);
    Ok(Extracted::Playlist(Playlist {
        id: id.clone(),
        title: base_title.clone(),
        extractor: "mastodon".into(),
        webpage_url: page.clone(),
        uploader: uploader.clone(),
        entries: (1..=media.len())
            .map(|n| Entry {
                url: format!("{local}#dx-item={n}"),
                id: Some(format!("{id}_{n}")),
                title: None,
                duration: jnum(media[n - 1], &["meta", "original", "duration"]),
                uploader: uploader.clone(),
            })
            .collect(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        let o = "https://mastodon.social".to_string();
        assert_eq!(status_ref("https://mastodon.social/@Gargron/109348390734165829"), Some((o.clone(), "109348390734165829".into(), None)));
        assert_eq!(status_ref("https://mastodon.social/@a@b.social/109348390734165829#dx-item=2"), Some((o.clone(), "109348390734165829".into(), Some(2))));
        assert_eq!(status_ref("https://mastodon.social/users/Gargron/statuses/109348390734165829"), Some((o, "109348390734165829".into(), None)));
        assert!(status_ref("https://pleroma.example/notice/AbCdEfGhIjKlMnOpQr").is_some());
        assert_eq!(status_ref("https://medium.com/@user/some-story-1234abcd"), None);
        assert_eq!(status_ref("https://www.tiktok.com/@user/video/7300000000000000000"), None);
        assert_eq!(status_ref("https://example.com/@user"), None);
    }

    #[test]
    fn text() {
        assert_eq!(plain_text("<p>Hello &amp; <a href=\"x\">world</a></p><p>two<br>lines</p>"), "Hello & world\ntwo\nlines");
    }
}
