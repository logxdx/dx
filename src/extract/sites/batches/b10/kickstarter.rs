//! Kickstarter project videos (`kickstarter.com/projects/<creator>/<project>/...`): the page's `data-video-url` MP4,
//! or, for a project that embeds another player (Vimeo, YouTube), the generic embed scan of the page, as yt-dlp's
//! KickStarterIE does. Kickstarter often answers a Cloudflare bot check, which dx reports as BLOCKED.

use super::common::is_challenge;
use crate::extract::sites::generic;
use crate::extract::util::{html_unescape, meta, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use regex::Regex;
use std::sync::OnceLock;

pub fn matches(url: &str) -> bool {
    project_id(url).is_some()
}

fn project_id(url: &str) -> Option<String> {
    if crate::extract::util::host(url) != "kickstarter.com" {
        return None;
    }
    match path_parts(url).as_slice() {
        [projects, id, _, ..] if projects == "projects" => Some(id.clone()),
        _ => None,
    }
}

fn title_of(html: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"(?s)<title>\s*(.*?)(?:\s*&mdash;\s*Kickstarter)?\s*</title>").unwrap());
    re.captures(html).map(|c| html_unescape(c[1].trim())).filter(|t| !t.is_empty())
}

fn video_url(html: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"data-video-url="(.*?)""#).unwrap());
    re.captures(html).map(|c| html_unescape(&c[1])).filter(|u| u.starts_with("http"))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = project_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (final_url, html) = http.get_text(url, &[]).await?;
    // (A Cloudflare challenge with its `cf-mitigated` header is already BLOCKED in `Http`.)
    if is_challenge(&html) {
        return Err(ExtractError::blocked("kickstarter.com"));
    }
    let title = title_of(&html).unwrap_or_else(|| id.clone());
    let Some(v) = video_url(&html) else {
        // No video of Kickstarter's own: an embedded player, if the page has one.
        return generic::from_html(&final_url, &html);
    };
    let ext = crate::extract::util::url_ext(&v).unwrap_or_else(|| "mp4".into());
    Ok(Extracted::Video(Media {
        id,
        title,
        extractor: "KickStarter".into(),
        webpage_url: final_url,
        description: meta(&html, &["og:description", "description"]),
        thumbnail: meta(&html, &["og:image"]),
        formats: vec![Format::http("mp4", &v, &ext)],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_page() {
        assert_eq!(project_id("https://www.kickstarter.com/projects/1404461844/intersection-the-story-of-josh-grant/description").as_deref(), Some("1404461844"));
        assert_eq!(project_id("https://www.kickstarter.com/projects/1420158244/power-drive-2000/widget/video.html").as_deref(), Some("1420158244"));
        assert_eq!(project_id("https://www.kickstarter.com/discover"), None);
        let html = r#"<title>Intersection: The Story of Josh Grant by Kyle Cowling &mdash; Kickstarter</title><div data-video-url="https://v.kickstarter.com/a/h264_high.mp4?x=1&amp;y=2">"#;
        assert_eq!(title_of(html).as_deref(), Some("Intersection: The Story of Josh Grant by Kyle Cowling"));
        assert_eq!(video_url(html).as_deref(), Some("https://v.kickstarter.com/a/h264_high.mp4?x=1&y=2"));
    }
}
