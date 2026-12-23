//! Cellebrite (`cellebrite.com/<lang>/<slug>`): a page with a Vidyard video, handed to dx's Vidyard extractor.

use super::common::{attributes, re};
use crate::extract::util::{host, path_parts};
use crate::extract::{ExtractError, Extracted, Http, Result};
use std::sync::OnceLock;

fn slug(url: &str) -> Option<String> {
    if host(url) != "cellebrite.com" {
        return None;
    }
    match path_parts(url).as_slice() {
        [lang, slug] if lang.len() <= 5 && lang.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') => Some(slug.clone()),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    slug(url).is_some()
}

/// The first Vidyard player a page embeds, as its `play.vidyard.com/<uuid>` link.
fn vidyard_embed(html: &str) -> Option<String> {
    static TAG: OnceLock<regex::Regex> = OnceLock::new();
    static LINK: OnceLock<regex::Regex> = OnceLock::new();
    for m in re(&TAG, r"(?is)<(?:img|div|script)\b[^>]*vidyard[^>]*>").find_iter(html) {
        if let Some(uuid) = attributes(m.as_str()).get("data-uuid").filter(|u| u.len() >= 16) {
            return Some(format!("https://play.vidyard.com/{uuid}"));
        }
    }
    re(&LINK, r"(?:play\.vidyard\.com/(?:player/)?|embed\.vidyard\.com/share/|\.vidyard\.com/watch/)([\w-]{16,})")
        .captures(html)
        .map(|c| format!("https://play.vidyard.com/{}", &c[1]))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    slug(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(url, &[]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("Cellebrite: no such page"),
        _ => e,
    })?;
    let url = vidyard_embed(&html).ok_or_else(|| ExtractError::unavailable("Cellebrite: no Vidyard video on this page"))?;
    Ok(Extracted::Url { url })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_embeds() {
        assert_eq!(
            slug("https://cellebrite.com/en/how-to-lawfully-collect-the-maximum-amount-of-data-from-android-devices/").as_deref(),
            Some("how-to-lawfully-collect-the-maximum-amount-of-data-from-android-devices")
        );
        assert!(slug("https://cellebrite.com/en/blog/x/").is_none());
        assert!(slug("https://example.com/en/x").is_none());
        let h = r#"<img class="vidyard-player-embed" src="https://play.vidyard.com/QV1U8a2yzcxigw7VFnqKyg.jpg" data-uuid="QV1U8a2yzcxigw7VFnqKyg" data-v="4">"#;
        assert_eq!(vidyard_embed(h).as_deref(), Some("https://play.vidyard.com/QV1U8a2yzcxigw7VFnqKyg"));
        assert_eq!(vidyard_embed(r#"<iframe src="//play.vidyard.com/QV1U8a2yzcxigw7VFnqKyg.html?v=3.1">"#).as_deref(), Some("https://play.vidyard.com/QV1U8a2yzcxigw7VFnqKyg"));
        assert!(crate::extract::sites::vidyard::matches("https://play.vidyard.com/QV1U8a2yzcxigw7VFnqKyg"));
    }
}
