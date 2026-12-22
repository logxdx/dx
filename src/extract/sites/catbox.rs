//! Catbox and Litterbox: files (`files.catbox.moe/<id>.<ext>`, `litter.catbox.moe/<id>.<ext>`) download as they are,
//! keeping their name; a collection (`catbox.moe/c/<id>`) is a playlist of its files.

use super::filehost;
use crate::extract::util::{host, html_unescape, path_parts};
use crate::extract::{Entry, ExtractError, Extracted, Http, Playlist, Result};
use regex::Regex;

pub fn matches(url: &str) -> bool {
    file_name(url).is_some() || album_id(url).is_some()
}

fn file_name(url: &str) -> Option<String> {
    if !matches!(host(url).as_str(), "files.catbox.moe" | "litter.catbox.moe") {
        return None;
    }
    match path_parts(url).as_slice() {
        [name] if filehost::ext_of(name) != "" => Some(name.clone()),
        _ => None,
    }
}

fn album_id(url: &str) -> Option<String> {
    if host(url) != "catbox.moe" {
        return None;
    }
    match path_parts(url).as_slice() {
        [c, id] if c == "c" && id.chars().all(|ch| ch.is_ascii_alphanumeric()) => Some(id.clone()),
        _ => None,
    }
}

/// The collection's title and its files, in page order.
fn parse_album(html: &str) -> (Option<String>, Vec<String>) {
    let title = Regex::new(r"<h1[^>]*>([^<]+)</h1>")
        .ok()
        .and_then(|r| r.captures(html).map(|c| html_unescape(c[1].trim())))
        .filter(|t| !t.is_empty());
    let re = Regex::new(r#"href=['"](https://(?:files|litter)\.catbox\.moe/[A-Za-z0-9]+\.[A-Za-z0-9]+)['"]"#).expect("valid regex");
    let mut files: Vec<String> = Vec::new();
    for c in re.captures_iter(html) {
        if !files.contains(&c[1].to_string()) {
            files.push(c[1].to_string());
        }
    }
    (title, files)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(id) = album_id(url) {
        let page = format!("https://catbox.moe/c/{id}");
        let (_, html) = http.get_text(&page, &[]).await?;
        let (title, files) = parse_album(&html);
        if files.is_empty() {
            return Err(ExtractError::unavailable("this Catbox collection is empty or gone"));
        }
        return Ok(Extracted::Playlist(Playlist {
            id: id.clone(),
            title: title.unwrap_or_else(|| id.clone()),
            extractor: "catbox".into(),
            webpage_url: page,
            uploader: None,
            entries: files
                .into_iter()
                .map(|f| Entry { title: f.rsplit('/').next().map(str::to_string), url: f, ..Default::default() })
                .collect(),
        }));
    }
    let name = file_name(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let p = http.peek(url, &[]).await?;
    let id = name.split('.').next().unwrap_or(&name).to_string();
    let m = filehost::file_media("catbox", &id, url, url, Some(name), p.size, p.content_type.as_deref());
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    #[test]
    fn links_and_albums() {
        assert!(super::matches("https://files.catbox.moe/8z6hs4.png"));
        assert!(super::matches("https://litter.catbox.moe/abc123.mp4"));
        assert!(super::matches("https://catbox.moe/c/zj34br"));
        assert!(!super::matches("https://catbox.moe/faq.php"));
        let html = "<h1>My &amp; set</h1><a href='https://files.catbox.moe/8z6hs4.png' data-fancybox><img src='https://files.catbox.moe/thumbs/t_8z6hs4.png'></a><a href='https://files.catbox.moe/0vzjwm.mp4'>x</a><a href='https://files.catbox.moe/8z6hs4.png'>dup</a>";
        let (t, f) = super::parse_album(html);
        assert_eq!(t.as_deref(), Some("My & set"));
        assert_eq!(f, vec!["https://files.catbox.moe/8z6hs4.png", "https://files.catbox.moe/0vzjwm.mp4"]);
    }
}
