//! Slutload (`[www.|mobile.]slutload.com/video/<slug>/<id>`, `/embed_player/<id>`, `/watch/<id>`): the embed page's
//! `data-video-url`, else the video page's `<video>` sources. Adult (age limit 18). The site now sits behind a
//! Cloudflare challenge (BLOCKED).

use super::common::{html5_media, re};
use crate::extract::util::html_unescape;
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use std::sync::OnceLock;

fn video_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:\w+\.)?slutload\.com/(?:video/[^/]+|embed_player|watch)/([^/]+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn data_attr(html: &str, what: &str) -> Option<String> {
    let r = regex::Regex::new(&format!(r#"data-video-{what}=(?:"([^"]+)"|'([^']+)')"#)).ok()?;
    let c = r.captures(html)?;
    Some(html_unescape(c.get(1).or(c.get(2))?.as_str()))
}

fn from_embed(html: &str, id: &str, url: &str) -> Option<Media> {
    let u = data_attr(html, "url")?;
    static TITLE: OnceLock<regex::Regex> = OnceLock::new();
    let title = re(&TITLE, r"<title>([^<]+)").captures(html).map(|c| html_unescape(c[1].trim())).unwrap_or_else(|| id.to_string());
    let ext = crate::extract::util::url_ext(&u).unwrap_or_else(|| "mp4".into());
    Some(Media {
        id: id.to_string(),
        title,
        extractor: "Slutload".into(),
        webpage_url: url.to_string(),
        thumbnail: data_attr(html, "preview"),
        age_limit: Some(18),
        formats: vec![Format::http("mp4", &u, &ext)],
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    if let Ok((_, embed)) = http.get_text(&format!("https://www.slutload.com/embed_player/{id}"), &[]).await {
        if let Some(m) = from_embed(&embed, &id, url) {
            return Ok(Extracted::Video(m));
        }
    }
    let page = format!("https://www.slutload.com/video/_/{id}/");
    let (_, html) = http.get_text(&page, &[]).await?;
    static H1: OnceLock<regex::Regex> = OnceLock::new();
    let title = re(&H1, r"<h1><strong>([^<]+)</strong>").captures(&html).map(|c| html_unescape(c[1].trim())).unwrap_or_else(|| id.clone());
    let (formats, subtitles, thumb) = html5_media(&page, &html).ok_or_else(|| ExtractError::unavailable("Slutload: no video on this page"))?;
    Ok(Extracted::Video(Media { id, title, extractor: "Slutload".into(), webpage_url: url.to_string(), age_limit: Some(18), formats, subtitles, thumbnail: thumb, ..Default::default() }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_embed() {
        assert_eq!(video_id("http://www.slutload.com/video/virginie-baisee-en-cam/TD73btpBqSxc/").as_deref(), Some("TD73btpBqSxc"));
        assert_eq!(video_id("http://mobile.slutload.com/video/masturbation-solo/fviFLmc6kzJ/").as_deref(), Some("fviFLmc6kzJ"));
        assert_eq!(video_id("http://www.slutload.com/embed_player/TD73btpBqSxc/").as_deref(), Some("TD73btpBqSxc"));
        assert_eq!(video_id("http://www.slutload.com/watch/TD73btpBqSxc/Virginie-Baisee-En-Cam.html").as_deref(), Some("TD73btpBqSxc"));
        let html = r#"<title>virginie baisee en cam</title><div data-video-url="https://cdn/x.mp4?a=1&amp;b=2" data-video-preview='https://cdn/p.jpg'>"#;
        let m = from_embed(html, "TD73btpBqSxc", "u").unwrap();
        assert_eq!(m.title, "virginie baisee en cam");
        assert_eq!(m.formats[0].url, "https://cdn/x.mp4?a=1&b=2");
        assert_eq!(m.thumbnail.as_deref(), Some("https://cdn/p.jpg"));
    }
}
