//! Soundgasm: an audio post (`soundgasm.net/u/<user>/<slug>`) and a user's posts as a list (`soundgasm.net/u/<user>`).

use super::common::{clean_html, search};
use crate::extract::util::{host, html_unescape, path_parts};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};

fn ok(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// (user, post slug).
fn parts(url: &str) -> Option<(String, Option<String>)> {
    if host(url) != "soundgasm.net" {
        return None;
    }
    let p = path_parts(url);
    match p.as_slice() {
        [u, user, slug, ..] if u == "u" && ok(user) && ok(slug) => Some((user.clone(), Some(slug.clone()))),
        [u, user] if u == "u" && !url.contains('?') => Some((user.clone(), None)),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    parts(url).is_some()
}

fn media(page: &str, user: &str, slug: &str, url: &str) -> Result<Media> {
    let audio = search(r#"(?s)m4a\s*:\s*["']([^"']+)["']"#, page)
        .ok_or_else(|| ExtractError::unavailable("Soundgasm: no audio on this page (removed?)"))?;
    let title = search(r#"<div[^>]+\bclass=["']jp-title[^>]+>([^<]+)"#, page).map(|t| html_unescape(t.trim())).unwrap_or_else(|| slug.to_string());
    let description = search(r#"(?s)<div[^>]+\bclass=["']jp-description[^>]+>(.+?)</div>"#, page)
        .or_else(|| search(r"(?s)<li>Description:\s(.*?)</li>", page))
        .map(|d| clean_html(&d))
        .filter(|d| !d.is_empty());
    let id = search(r"/([^/]+)\.m4a", &audio).unwrap_or_else(|| slug.to_string());
    Ok(Media {
        id,
        title,
        extractor: "soundgasm".into(),
        webpage_url: url.to_string(),
        description,
        uploader: Some(user.to_string()),
        uploader_id: Some(user.to_string()),
        formats: vec![Format::http("m4a", &audio, "m4a").audio_only("aac")],
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (user, slug) = parts(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http.get_text(url, &[]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("Soundgasm: no such post or user"),
        _ => e,
    })?;
    match slug {
        Some(slug) => Ok(Extracted::Video(media(&page, &user, &slug, url)?)),
        None => {
            let re = regex::Regex::new(&format!(r#"href="([^"]+/u/{}/[^"]+)""#, regex::escape(&user))).expect("profile link pattern");
            let mut seen = std::collections::HashSet::new();
            let entries = re
                .captures_iter(&page)
                .map(|c| html_unescape(&c[1]))
                .filter(|u| seen.insert(u.clone()))
                .map(|u| Entry { url: crate::extract::util::url_join(url, &u), uploader: Some(user.clone()), ..Default::default() })
                .collect();
            Ok(Extracted::Playlist(Playlist {
                id: user.clone(),
                title: user.clone(),
                extractor: "soundgasm:profile".into(),
                webpage_url: url.to_string(),
                uploader: Some(user),
                entries,
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(parts("http://soundgasm.net/u/ytdl/Piano-sample"), Some(("ytdl".into(), Some("Piano-sample".into()))));
        assert_eq!(parts("http://soundgasm.net/u/ytdl"), Some(("ytdl".into(), None)));
        assert_eq!(parts("http://soundgasm.net/u/ytdl/"), Some(("ytdl".into(), None)));
        assert_eq!(parts("http://soundgasm.net/about"), None);
    }

    #[test]
    fn page() {
        let p = r#"<div class="jp-title" aria-label="title">Piano sample</div>
      <div class="jp-description">
        <p>Royalty Free Sample Music</p>
      </div> m4a: "https://media.soundgasm.net/sounds/88abd.m4a","#;
        let m = media(p, "ytdl", "Piano-sample", "https://u").unwrap();
        assert_eq!((m.id.as_str(), m.title.as_str()), ("88abd", "Piano sample"));
        assert_eq!(m.description.as_deref(), Some("Royalty Free Sample Music"));
    }
}
