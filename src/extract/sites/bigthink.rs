//! Big Think videos (`bigthink.com/<section>/<slug>/`, `bigthink.com/series/<series>/<slug>/`): the page's JW Player
//! media, with the page's own title and description (the player's are the editors' file names). A page without a
//! video goes on to `generic`.

use crate::extract::util::{host, html_unescape, meta, path_parts};
use crate::extract::{Extracted, Http, Result};
use regex::Regex;
use std::sync::OnceLock;

const NOT_ARTICLES: &[&str] = &["people", "my-classes", "tag", "topics", "category", "author", "wp-content", "feed", "about", "books"];

pub fn matches(url: &str) -> bool {
    let p = path_parts(url);
    host(url) == "bigthink.com" && p.len() >= 2 && !NOT_ARTICLES.contains(&p[0].as_str())
}

/// The first JW Player media the page plays.
fn jw_media(html: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"cdn\.jwplayer\.com/(?:manifests|v2/media|videos)/([A-Za-z0-9]{8})\b"#).expect("valid regex"));
    Some(re.captures(html)?[1].to_string())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (page, html) = http.get_text(url, &[]).await?;
    let Some(id) = jw_media(&html) else {
        return super::generic::extract(http, url).await;
    };
    match super::jwplayer::extract(http, &format!("https://cdn.jwplayer.com/v2/media/{id}")).await? {
        Extracted::Video(mut m) => {
            if let Some(t) = meta(&html, &["og:title"]).map(|t| html_unescape(&t)).filter(|t| !t.trim().is_empty()) {
                m.title = t;
            }
            m.description = meta(&html, &["og:description", "description"]).or(m.description);
            m.thumbnail = meta(&html, &["og:image"]).or(m.thumbnail);
            m.uploader = Some("Big Think".into());
            m.extractor = "bigthink".into();
            m.webpage_url = meta(&html, &["og:url"]).unwrap_or(page);
            Ok(Extracted::Video(m))
        }
        other => Ok(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_media() {
        assert!(matches("https://bigthink.com/series/conversations/robert-greene-sublime/"));
        assert!(matches("https://bigthink.com/perception-box/time-and-reality-explained/"));
        assert!(!matches("https://bigthink.com/people/brian-greene/"));
        assert!(!matches("https://bigthink.com/videos/"));
        let html = r#"<script src="https://cdn.jwplayer.com/libraries/FvQKszTI.js"></script><link href="https://cdn.jwplayer.com/manifests/eUg7JzzT.m3u8">"#;
        assert_eq!(jw_media(html).as_deref(), Some("eUg7JzzT"));
        assert_eq!(jw_media(r#"<script src="https://cdn.jwplayer.com/libraries/FvQKszTI.js"></script>"#), None);
    }
}
