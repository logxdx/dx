//! Audiodraft contest entries: a contest's own subdomain (`<contest>.audiodraft.com/entry/<n>`, whose page names the
//! player entry) and the main site's contest pages (`www.audiodraft.com/contests/<slug>#entries&eid=<n>`). The
//! player's info endpoint answers the MP3 link and the entry's designer.

use super::common::{re, search};
use crate::extract::util::jstr;
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;
use std::sync::OnceLock;

#[derive(Debug, PartialEq)]
enum Kind {
    /// `<contest>.audiodraft.com/entry/<n>`: the page names the player entry.
    Custom,
    /// `www.audiodraft.com/contests/...#entries&eid=<n>`: the entry id itself.
    Generic(String),
}

fn kind(url: &str) -> Option<Kind> {
    static CUSTOM: OnceLock<regex::Regex> = OnceLock::new();
    static GENERIC: OnceLock<regex::Regex> = OnceLock::new();
    if let Some(c) = re(&GENERIC, r"^https?://www\.audiodraft\.com/contests/[^/#]+#entries&eid=(\d+)").captures(url) {
        return Some(Kind::Generic(c[1].to_string()));
    }
    re(&CUSTOM, r"^https?://[-\w]+\.audiodraft\.com/entry/\d+").is_match(url).then_some(Kind::Custom)
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn num(v: &Value, k: &str) -> Option<String> {
    match &v[k] {
        Value::Number(n) => Some(n.to_string()),
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        _ => None,
    }
}

fn media(d: &Value, url: &str) -> Result<Media> {
    let id = num(d, "entry_id").ok_or_else(|| ExtractError::unavailable("Audiodraft: entry not found"))?;
    let file = jstr(d, &["path"]).filter(|p| p.starts_with("http")).ok_or_else(|| ExtractError::unavailable("Audiodraft: this entry has no audio"))?;
    Ok(Media {
        title: jstr(d, &["entry_title"]).unwrap_or_else(|| id.clone()),
        extractor: "Audiodraft".into(),
        webpage_url: jstr(d, &["entry_url"]).filter(|u| u.starts_with("http")).unwrap_or_else(|| url.to_string()),
        uploader: jstr(d, &["designer_name"]),
        uploader_id: num(d, "designer_id"),
        like_count: num(d, "entry_likes").and_then(|l| l.parse().ok()),
        formats: vec![Format::http("mp3", &file, "mp3").audio_only("mp3")],
        id,
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let entry = match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Generic(id) => format!("player_entry_{id}"),
        Kind::Custom => {
            let (_, html) = http.get_text(url, &[]).await?;
            search(&html, &[r"playAudio\('(player_entry_\d+)'\);"]).ok_or_else(|| ExtractError::unavailable("Audiodraft: no player entry on this page"))?
        }
    };
    let body = http
        .post_form(
            "https://www.audiodraft.com/scripts/general/player/getPlayerInfoNew.php",
            &[("id", &entry)],
            &[("X-Requested-With", "XMLHttpRequest")],
        )
        .await?;
    let d: Value = serde_json::from_str(body.trim()).map_err(|_| ExtractError::unavailable("Audiodraft: entry not found"))?;
    Ok(Extracted::Video(media(&d, url)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls() {
        assert_eq!(kind("http://nokiatune.audiodraft.com/entry/5874"), Some(Kind::Custom));
        assert_eq!(
            kind("https://www.audiodraft.com/contests/570-Score-A-Video-Surprise-Us#entries&eid=30138"),
            Some(Kind::Generic("30138".into()))
        );
        assert!(!matches("https://www.audiodraft.com/contests/570-Score-A-Video-Surprise-Us"));
    }

    #[test]
    fn parse() {
        let d = json!({"path": "https://s3.example/a.mp3", "entry_id": 9485, "designer_name": "unclemaki", "designer_id": "13512",
            "entry_title": "Hula Hula Calls", "entry_likes": "3", "entry_url": "http://nokiatune.audiodraft.com/entry/5874"});
        let m = media(&d, "x").unwrap();
        assert_eq!((m.id.as_str(), m.title.as_str()), ("9485", "Hula Hula Calls"));
        assert_eq!(m.uploader_id.as_deref(), Some("13512"));
        assert_eq!(m.like_count, Some(3));
        assert!(m.formats[0].is_audio_only());
    }
}
