//! MuseScore scores (`musescore.com/user/<n>/scores/<id>`, `musescore.com/<user>/scores/<id>`,
//! `musescore.com/<user>/<score-name>`): the score's MP3 rendering from `/api/jmuse`, which the web player asks for
//! with a short token (the first 4 hex digits of `md5(<id> + "mp30gs")`). MuseScore puts a connection check in front
//! of non-browser clients at times; dx then answers BLOCKED.

use crate::extract::util::{host, meta, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use md5::{Digest, Md5};

/// First path segments that are site sections, not user names.
const SECTIONS: [&str; 16] = [
    "sheetmusic", "hub", "groups", "group", "learn", "courses", "upload", "dashboard", "settings", "news", "about",
    "contact", "user", "notifications", "my-scores", "song",
];

pub fn matches(url: &str) -> bool {
    if host(url) != "musescore.com" {
        return false;
    }
    let p = path_parts(url);
    let p: Vec<&str> = p.iter().map(String::as_str).collect();
    match p.as_slice() {
        ["user", n, "scores", id] => n.chars().all(|c| c.is_ascii_digit()) && id.chars().all(|c| c.is_ascii_digit()),
        [_, "scores", id] => id.chars().all(|c| c.is_ascii_digit()) && !id.is_empty(),
        [user, slug] => !SECTIONS.contains(user) && *slug != "scores" && !slug.is_empty(),
        _ => false,
    }
}

fn auth_token(id: &str) -> String {
    let d = Md5::digest(format!("{id}mp30gs").as_bytes());
    d.iter().map(|b| format!("{b:02x}")).collect::<String>()[..4].to_string()
}

/// The score id: the last path segment when it is a number.
fn numeric_id(url: &str) -> Option<String> {
    path_parts(url).last().filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit())).cloned()
}

fn blocked(e: ExtractError) -> ExtractError {
    match e.code {
        // A 403 here is MuseScore's "Checking your connection" page.
        "HTTP_FORBIDDEN" => ExtractError::blocked("musescore.com"),
        "NOT_FOUND" => ExtractError::unavailable("MuseScore: no such score"),
        _ => e,
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (final_url, html) = http.get_text(url, &[]).await.map_err(blocked)?;
    if html.contains("<title>Checking your connection</title>") {
        return Err(ExtractError::blocked("musescore.com"));
    }
    let canonical = meta(&html, &["og:url"]).unwrap_or(final_url);
    let id = numeric_id(&canonical).or_else(|| numeric_id(url)).ok_or_else(|| ExtractError::parse("MuseScore: no score id on the page"))?;
    let token = auth_token(&id);
    let api = format!("https://musescore.com/api/jmuse?id={id}&index=0&type=mp3");
    let d = http.get_json(&api, &[("authorization", &token)]).await.map_err(blocked)?;
    let mp3 = d["info"]["url"].as_str().filter(|u| u.starts_with("http")).ok_or_else(|| ExtractError::unavailable("MuseScore gave no audio for this score"))?;
    let title = meta(&html, &["og:title"]).unwrap_or_else(|| id.clone());
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title,
        extractor: "MuseScore".into(),
        webpage_url: canonical,
        uploader: meta(&html, &["musescore:author"]),
        description: meta(&html, &["og:description", "description"]),
        thumbnail: meta(&html, &["og:image"]),
        formats: vec![Format::http("mp3", mp3, "mp3").audio_only("mp3")],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert!(matches("https://musescore.com/user/73797/scores/142975"));
        assert!(matches("https://musescore.com/user/36164500/scores/6837638"));
        assert!(matches("https://musescore.com/classicman/fur-elise"));
        assert!(matches("https://musescore.com/minh_cuteee/scores/6555384"));
        assert!(!matches("https://musescore.com/sheetmusic/piano"));
        assert!(!matches("https://musescore.com/user/73797"));
        assert!(!matches("https://musescore.com/"));
        assert_eq!(numeric_id("https://musescore.com/user/73797/scores/142975").as_deref(), Some("142975"));
        assert_eq!(numeric_id("https://musescore.com/classicman/fur-elise"), None);
    }

    #[test]
    fn token() {
        // The first four hex digits of md5("142975mp30gs"), as the web player sends them.
        assert_eq!(auth_token("142975"), "096c");
    }
}
