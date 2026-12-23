//! LoveHomePorn (`lovehomeporn.com/video/<id>/<slug>`): the Nuevo player config (`/media/nuevo/config.php?key=<id>`)
//! names the SD and HD files. Without an account the site now leaves both empty and the page only plays a short
//! "SFW preview", so such videos answer LOGIN_REQUIRED.

use super::common::search;
use crate::extract::util::{html_unescape, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

fn video_id(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    if u.host_str()?.trim_start_matches("www.") != "lovehomeporn.com" {
        return None;
    }
    match path_parts(url).as_slice() {
        [v, id, ..] if v == "video" && !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()) => Some(id.clone()),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// The text of element `tag` of a Nuevo config (CDATA unwrapped), empty ones as `None`.
fn xml_text(xml: &str, tag: &str) -> Option<String> {
    let s = search(xml, &[&format!(r"(?s)<{tag}>\s*(?:<!\[CDATA\[)?(.*?)(?:\]\]>)?\s*</{tag}>")])?;
    let s = html_unescape(s.trim());
    (!s.is_empty()).then_some(s)
}

/// The media of a Nuevo player config (yt-dlp's `NuevoBaseIE._extract_nuevo`).
pub fn nuevo(xml: &str, id: &str) -> Option<Media> {
    let title = xml_text(xml, "title")?;
    let mut formats = Vec::new();
    for (tag, fid) in [("file", "sd"), ("filehd", "hd")] {
        if let Some(u) = xml_text(xml, tag).filter(|u| u.starts_with("http")) {
            formats.push(Format::http(fid, &u, "mp4"));
        }
    }
    Some(Media {
        id: xml_text(xml, "mediaid").unwrap_or_else(|| id.to_string()),
        title,
        thumbnail: xml_text(xml, "image").or_else(|| xml_text(xml, "thumb")),
        duration: xml_text(xml, "duration").and_then(|d| d.parse().ok()),
        formats,
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, xml) = http.get_text(&format!("https://lovehomeporn.com/media/nuevo/config.php?key={id}"), &[]).await?;
    let mut m = nuevo(&xml, &id).ok_or_else(|| ExtractError::unavailable("LoveHomePorn: this video does not exist"))?;
    if m.formats.is_empty() {
        return Err(ExtractError::login("LoveHomePorn: the full video needs a signed-in account (use --cookies); only a short preview plays without one"));
    }
    m.extractor = "LoveHomePorn".into();
    m.webpage_url = url.to_string();
    m.age_limit = Some(18);
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(
            video_id("http://lovehomeporn.com/video/48483/stunning-busty-brunette-girlfriend-sucking-and-riding-a-big-dick#menu").as_deref(),
            Some("48483")
        );
        assert_eq!(video_id("https://lovehomeporn.com/video/133921").as_deref(), Some("133921"));
        assert!(!matches("https://lovehomeporn.com/videos/new"));
    }

    #[test]
    fn config() {
        let xml = "<?xml version=\"1.0\"?>\n<config>\n<file>http://cdn/a.mp4</file>\n<filehd></filehd><duration>238.47</duration><mediaid>48483</mediaid><title><![CDATA[Stunning &amp; busty]]></title><image>https://t/1.jpg</image>";
        let m = nuevo(xml, "x").unwrap();
        assert_eq!(m.title, "Stunning & busty");
        assert_eq!(m.id, "48483");
        assert_eq!(m.duration, Some(238.47));
        assert_eq!(m.formats.len(), 1);
        assert_eq!(m.formats[0].format_id, "sd");
        assert!(nuevo("<config>\nInvalid video", "x").is_none());
    }
}
