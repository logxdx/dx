//! JoVE (`jove.com/video/<id>/<slug>`): the page names its chapters XML (`/video-chapters?videoid=<n>`), whose root
//! `video` attribute is the MP4. JoVE sits behind an AWS WAF that answers scripted clients with an empty 202 (a bot
//! check dx doesn't solve): that answers BLOCKED.

use super::common::{clean_html, media, search};
use crate::extract::util::{date_from_iso, html_unescape, meta};
use crate::extract::{ExtractError, Extracted, Format, Http, Result};

fn video_id(url: &str) -> Option<String> {
    search(url, &[r"^https?://(?:www\.)?jove\.com/video/(\d+)"])
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// The `video` attribute of the chapters XML's root element.
fn chapters_video(xml: &str) -> Option<String> {
    let root = search(xml, &[r"(?s)<(?:[a-zA-Z_][\w:.-]*)(\s[^>]*?\bvideo\s*=\s*[^>]*)>"])?;
    search(&root, &[r#"\bvideo\s*=\s*"([^"]+)""#, r"\bvideo\s*=\s*'([^']+)'"]).map(|v| html_unescape(&v))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http.get_text(url, &[]).await?;
    if page.trim().is_empty() {
        return Err(ExtractError::blocked("jove.com"));
    }
    let cid = search(&page, &[r"/video-chapters\?videoid=([0-9]+)"]).ok_or_else(|| ExtractError::parse("JoVE: no chapters id in the page"))?;
    let (_, xml) = http.get_text(&format!("https://www.jove.com/video-chapters?videoid={cid}"), &[("Referer", url)]).await?;
    if xml.trim().is_empty() {
        return Err(ExtractError::blocked("jove.com"));
    }
    let file = chapters_video(&xml).ok_or_else(|| ExtractError::parse("JoVE: failed to get the video URL"))?;
    let title = meta(&page, &["citation_title", "og:title"]).unwrap_or_else(|| id.clone());
    let mut m = media("Jove", &id, &title, url);
    m.thumbnail = meta(&page, &["og:image"]);
    m.description = search(&page, &[r#"(?s)<div id="section_body_summary"><p class="jove_content">(.+?)</p>"#]).map(|d| clean_html(&d));
    m.upload_date = meta(&page, &["citation_publication_date"]).and_then(|d| date_from_iso(&d.replace('/', "-")));
    m.formats = vec![Format::http("mp4", &file, "mp4")];
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_xml() {
        assert_eq!(video_id("http://www.jove.com/video/2744/electrode-positioning").as_deref(), Some("2744"));
        assert!(video_id("https://www.jove.com/science-education/1").is_none());
        let x = r#"<?xml version="1.0"?><chapters video="https://cdn.jove.com/a/2744.mp4?x=1&amp;y=2" poster="p.png"><chapter/></chapters>"#;
        assert_eq!(chapters_video(x).as_deref(), Some("https://cdn.jove.com/a/2744.mp4?x=1&y=2"));
    }
}
