//! NonkTube (`nonktube.com/video/<id>/...`, `/embed/<id>`, `/media/nuevo/embed.php?id=<id>`): the page's HTML5
//! player sources, under the page's `og:title`. The site sits behind a Cloudflare challenge, which dx answers with
//! BLOCKED.

use super::common::{html5_formats, html5_sources, media, search};
use crate::extract::util::meta;
use crate::extract::{ExtractError, Extracted, Http, Result};

fn video_id(url: &str) -> Option<String> {
    search(url, &[r"^https?://(?:www\.)?nonktube\.com/(?:(?:video|embed)/|media/nuevo/embed\.php\?.*?\bid=)(\d+)"])
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (final_url, page) = http.get_text(url, &[]).await?;
    let formats = html5_formats(&html5_sources(&final_url, &page));
    if formats.is_empty() {
        return Err(ExtractError::unavailable("NonkTube: no video on the page"));
    }
    let title = meta(&page, &["og:title"]).ok_or_else(|| ExtractError::parse("NonkTube: no title on the page"))?;
    let mut m = media("NonkTube", &id, &title, url);
    m.formats = formats;
    m.thumbnail = meta(&page, &["og:image"]);
    m.age_limit = Some(18);
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(video_id("https://www.nonktube.com/video/118636/sensual-wife").as_deref(), Some("118636"));
        assert_eq!(video_id("https://www.nonktube.com/embed/118636").as_deref(), Some("118636"));
        assert_eq!(video_id("https://nonktube.com/media/nuevo/embed.php?key=a&id=55").as_deref(), Some("55"));
        assert!(video_id("https://www.nonktube.com/videos/").is_none());
    }
}
