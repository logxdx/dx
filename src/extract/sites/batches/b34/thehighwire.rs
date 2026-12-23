//! The HighWire videos (`thehighwire.com/ark-videos/<slug>`): the page embeds an Ark Engine player whose HTML5
//! `<video>` lists the HLS playlist and the MP4; title and description come from the page.

use super::common::{attrs, clean_html, element_by_class, html5_formats, html5_sources, media, rx, search};
use crate::extract::util::meta;
use crate::extract::{ExtractError, Extracted, Http, Result};

fn slug(url: &str) -> Option<String> {
    search(url, &[r"^https?://(?:www\.)?thehighwire\.com/ark-videos/([^/?#]+)"])
}

pub fn matches(url: &str) -> bool {
    slug(url).is_some()
}

/// The `src` of the page's `class="ark-video-embed"` element.
fn embed_url(page: &str) -> Option<String> {
    let tag = rx(r#"(?is)<[a-z]+\b[^>]*\sclass\s*=\s*["'](?:[^"']*\s)?ark-video-embed(?:\s[^"']*)?["'][^>]*>"#).find(page)?;
    attrs(tag.as_str()).get("src").filter(|s| s.starts_with("http")).cloned()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = slug(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http.get_text(url, &[]).await?;
    let embed = embed_url(&page).ok_or_else(|| ExtractError::unavailable("The HighWire: no video player on the page"))?;
    let (_, player) = http.get_text(&embed, &[("Referer", url)]).await?;
    let formats = html5_formats(&html5_sources(&embed, &player));
    if formats.is_empty() {
        return Err(ExtractError::unavailable("The HighWire: the player has no video"));
    }
    let title = element_by_class(&page, "section-header").map(|t| clean_html(&t)).filter(|t| !t.is_empty()).unwrap_or_else(|| id.clone());
    let mut m = media("TheHighWire", &id, &title, url);
    m.formats = formats;
    m.description = element_by_class(&page, "episode-description__copy").map(|t| clean_html(&t)).filter(|t| !t.is_empty());
    m.thumbnail = search(&player, &[r#"<video\b[^>]*\sposter="([^"]+)""#]).or_else(|| meta(&page, &["og:image"]));
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_embed() {
        assert_eq!(slug("https://thehighwire.com/ark-videos/the-deposition-of-stanley-plotkin/").as_deref(), Some("the-deposition-of-stanley-plotkin"));
        assert!(slug("https://thehighwire.com/videos/").is_none());
        let p = r#"<iframe id="ark-video-x" class="ark-video-embed" src="https://app.arkengine.com/embed/x" allow="fullscreen"></iframe>"#;
        assert_eq!(embed_url(p).as_deref(), Some("https://app.arkengine.com/embed/x"));
    }
}
