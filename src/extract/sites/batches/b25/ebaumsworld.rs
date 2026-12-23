//! eBaum's World videos (`ebaumsworld.com/videos/<slug>/<id>/`) through the old player's XML config
//! (`/video/player/<id>`: file, title, description, image, username); when that is gone, the page's own `og:video`.

use super::common::{media, search};
use crate::extract::util::{html_unescape, meta, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Result};

fn video_id(url: &str) -> Option<String> {
    search(url, &[r"^https?://(?:www\.)?ebaumsworld\.com/videos/[^/]+/(\d+)"])
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// The text of `<tag>` in the player XML (CDATA unwrapped).
fn xml_text(xml: &str, tag: &str) -> Option<String> {
    let raw = search(xml, &[&format!(r"(?s)<{tag}>(.*?)</{tag}>")])?;
    let raw = raw.trim();
    let raw = raw.strip_prefix("<![CDATA[").and_then(|r| r.strip_suffix("]]>")).unwrap_or(raw);
    Some(html_unescape(raw.trim())).filter(|s| !s.is_empty())
}

fn format_of(u: &str) -> Format {
    if url_ext(u).as_deref() == Some("m3u8") {
        Format::hls("hls", u)
    } else {
        Format::http("mp4", u, "mp4")
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let xml = http.get_text(&format!("https://www.ebaumsworld.com/video/player/{id}"), &[]).await.map(|(_, b)| b).unwrap_or_default();
    if let Some(file) = xml_text(&xml, "file").filter(|f| f.starts_with("http")) {
        let mut m = media("EbaumsWorld", &id, &xml_text(&xml, "title").unwrap_or_else(|| id.clone()), url);
        m.description = xml_text(&xml, "description");
        m.thumbnail = xml_text(&xml, "image");
        m.uploader = xml_text(&xml, "username");
        m.formats = vec![format_of(&file)];
        return Ok(Extracted::Video(m));
    }
    let (_, page) = http.get_text(url, &[]).await.map_err(|e| match e.code {
        "HTTP_STATUS" | "NOT_FOUND" => ExtractError::unavailable(format!("eBaum's World: the video page is not available ({})", e.message)),
        _ => e,
    })?;
    let file = meta(&page, &["og:video:secure_url", "og:video:url", "og:video"])
        .filter(|u| u.starts_with("http"))
        .ok_or_else(|| ExtractError::unavailable("eBaum's World: no video in the page"))?;
    let mut m = media("EbaumsWorld", &id, &meta(&page, &["og:title"]).unwrap_or_else(|| id.clone()), url);
    m.description = meta(&page, &["og:description", "description"]);
    m.thumbnail = meta(&page, &["og:image"]);
    m.formats = vec![format_of(&file)];
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_xml() {
        assert_eq!(video_id("http://www.ebaumsworld.com/videos/a-giant-python-opens-the-door/83367677/").as_deref(), Some("83367677"));
        assert!(video_id("https://www.ebaumsworld.com/pictures/x/1/").is_none());
        let x = "<config><file>https://media.ebaumsworld.com/a.mp4</file><title><![CDATA[A Giant Python Opens The Door]]></title><username>jihadpizza</username></config>";
        assert_eq!(xml_text(x, "file").as_deref(), Some("https://media.ebaumsworld.com/a.mp4"));
        assert_eq!(xml_text(x, "title").as_deref(), Some("A Giant Python Opens The Door"));
        assert_eq!(xml_text(x, "description"), None);
    }
}
