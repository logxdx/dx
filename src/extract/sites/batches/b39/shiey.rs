//! Shiey (yt-dlp's Shiey): `shiey.com/videos/v/<slug>`. The page's `data-controller="VideoEmbed"` element carries a
//! `data-config-embed-video` JSON whose `oembedHtml` is a Vimeo iframe; the Vimeo player link is handed on, with
//! the page as its Referer (as yt-dlp's `VimeoIE._extract_url` smuggles it).

use super::common::{attrs, rx};
use crate::extract::util::smuggle_referer;
use crate::extract::{ExtractError, Extracted, Http, Result};
use serde_json::Value;

fn slug(url: &str) -> Option<String> {
    rx(r"^https?://(?:www\.)?shiey\.com/videos/v/([^/?#]+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    slug(url).is_some()
}

/// The Vimeo player link inside the page's VideoEmbed config.
fn vimeo_link(html: &str) -> Option<String> {
    let tag = rx(r#"(?is)<[a-z][\w-]*\b[^>]*data-controller\s*=\s*["']VideoEmbed["'][^>]*>"#).find(html)?;
    let cfg: Value = serde_json::from_str(attrs(tag.as_str()).get("data-config-embed-video")?).ok()?;
    let oembed = cfg["oembedHtml"].as_str()?;
    let src = rx(r#"<iframe[^>]+src=["']((?:https?:)?//player\.vimeo\.com/video/[^"']+)["']"#).captures(oembed)?[1].to_string();
    Some(if src.starts_with("//") { format!("https:{src}") } else { src }.replace("&amp;", "&"))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    slug(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (final_url, html) = http.get_text(url, &[]).await?;
    match vimeo_link(&html) {
        Some(v) => Ok(Extracted::Url { url: smuggle_referer(&v, &final_url) }),
        None if html.contains("patreon-locked") || html.contains("ptrn-locked") => {
            Err(ExtractError::login("Shiey: this video is for Patreon members; pass --cookies from a signed-in browser"))
        }
        None => Err(ExtractError::parse("Shiey: no video embed on the page")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_embed() {
        assert_eq!(slug("https://www.shiey.com/videos/v/train-journey-to-edge-of-serbia-ep-2").as_deref(), Some("train-journey-to-edge-of-serbia-ep-2"));
        assert!(!matches("https://shiey.com/videos/4x4-journey-across-wildlands-of-georgia/"));
        let h = r#"<div data-controller="VideoEmbed" data-config-embed-video="{&quot;oembedHtml&quot;:&quot;&lt;iframe src=\&quot;https://player.vimeo.com/video/1080358514?app_id=122963&amp;h=abc\&quot; width=\&quot;640\&quot;&gt;&lt;/iframe&gt;&quot;}"></div>"#;
        assert_eq!(vimeo_link(h).as_deref(), Some("https://player.vimeo.com/video/1080358514?app_id=122963&h=abc"));
    }
}
