//! Business Insider (`businessinsider.com`, `businessinsider.nl` and regional subdomains): the article's JW Player
//! video, read from JW's feed under the page's own title.

use super::common::{jw_media, search, search_html};
use crate::extract::util::{host, meta, path_parts};
use crate::extract::{ExtractError, Extracted, Http, Result};

pub fn matches(url: &str) -> bool {
    let h = host(url);
    let site = ["businessinsider.com", "businessinsider.nl"].iter().any(|d| h == *d || h.ends_with(&format!(".{d}")));
    site && !path_parts(url).is_empty()
}

/// The 8-character JW Player media id of the page's video.
fn jw_id(html: &str) -> Option<String> {
    search(
        html,
        &[
            r#"data-media-id=["']([a-zA-Z0-9]{8})["']"#,
            r#"id=["']jwplayer_([a-zA-Z0-9]{8})"#,
            r"(?:jwplatform\.com/players/|jwplayer\.com/v2/media/|jwplayer_)([a-zA-Z0-9]{8})\b",
        ],
    )
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (page, html) = http.get_text(url, &[]).await?;
    let id = jw_id(&html).ok_or_else(|| ExtractError::unavailable("Business Insider: no video on this page"))?;
    let mut m = jw_media(http, &id, "businessinsider", &page).await?;
    if let Some(t) = meta(&html, &["og:title", "twitter:title"]).or_else(|| search_html(&html, &[r"(?s)<h1[^>]*>(.*?)</h1>"])) {
        if m.title.is_empty() || m.title == m.id {
            m.title = t;
        }
    }
    if m.description.as_deref().is_none_or(|d| d.trim().is_empty()) {
        m.description = meta(&html, &["og:description", "description"]);
    }
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_ids() {
        assert!(matches("http://uk.businessinsider.com/how-much-radiation-youre-exposed-to-in-everyday-life-2016-6"));
        assert!(matches("https://www.businessinsider.nl/5-scientifically-proven-things-make-you-less-attractive-2017-7/"));
        assert!(matches("http://www.businessinsider.com/excel-index-match-vlookup-video-how-to-2015-2?IR=T"));
        assert!(!matches("https://www.businessinsider.com/"));
        assert!(!matches("https://notbusinessinsider.com/a"));
        let h = r#"<div class="x" data-media-id="24hZsa73" data-x="1"></div><a href="https://cdn.jwplayer.com/v2/media/ZZZZZZZZ/poster.jpg">"#;
        assert_eq!(jw_id(h).as_deref(), Some("24hZsa73"));
        assert_eq!(jw_id(r#"<img src="https://cdn.jwplayer.com/v2/media/ab12CD34/poster.jpg">"#).as_deref(), Some("ab12CD34"));
        assert_eq!(jw_id(r#"{"id":"homepage"}"#), None);
    }
}
