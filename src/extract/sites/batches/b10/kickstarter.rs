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
    let re = RE.get_or_init(|| Regex::new(r"(?s)<title>\s*(.*?)(?:\s*(?:&mdash;|—)\s*Kickstarter)?\s*</title>").unwrap());
    // A project page's title repeats the name after a `»` (`<name> &raquo; <section> — Kickstarter`).
    re.captures(html)
        .map(|c| html_unescape(c[1].split(" &raquo; ").next().unwrap_or("").split(" » ").next().unwrap_or("").trim()))
        .filter(|t| !t.is_empty())
}

/// The player's poster image: (link, project name from its `alt="<name> project video thumbnail"`).
fn poster(html: &str) -> (Option<String>, Option<String>) {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"<img[^>]+class="[^"]*\bposter\b[^"]*"[^>]*>"#).unwrap());
    let Some(tag) = re.find(html).map(|m| m.as_str()) else { return (None, None) };
    let attr = |n: &str| {
        Regex::new(&format!(r#"\b{n}="([^"]*)""#)).ok().and_then(|r| r.captures(tag).map(|c| html_unescape(&c[1])))
    };
    (attr("src"), attr("alt").map(|a| a.trim_end_matches(" project video thumbnail").to_string()).filter(|a| !a.is_empty()))
}

/// The project video: the old pages' `data-video-url`, or the `<source>` files (`..._h264_high.mp4`,
/// `..._h264_base.mp4`) of today's player, as (format id, link).
fn video_urls(html: &str) -> Vec<(String, String)> {
    static OLD: OnceLock<Regex> = OnceLock::new();
    static SRC: OnceLock<Regex> = OnceLock::new();
    let old = OLD.get_or_init(|| Regex::new(r#"data-video-url="(.*?)""#).unwrap());
    if let Some(u) = old.captures(html).map(|c| html_unescape(&c[1])).filter(|u| u.starts_with("http")) {
        return vec![("mp4".into(), u)];
    }
    let src = SRC.get_or_init(|| Regex::new(r#"<source[^>]+src=["'](https?://[^"']*kickstarter\.com/[^"']+?\.mp4[^"']*)["']"#).unwrap());
    let mut out: Vec<(String, String)> = Vec::new();
    for c in src.captures_iter(html) {
        let u = html_unescape(&c[1]);
        let name = u.split('?').next().unwrap_or(&u).rsplit('/').next().unwrap_or("").trim_end_matches(".mp4").to_string();
        let id = name.rsplit('_').next().filter(|q| !q.is_empty() && name.contains("h264")).unwrap_or("mp4").to_string();
        if !out.iter().any(|(_, x)| *x == u) {
            out.push((id, u));
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = project_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (final_url, html) = http.get_text(url, &[]).await?;
    // (A Cloudflare challenge with its `cf-mitigated` header is already BLOCKED in `Http`.)
    if is_challenge(&html) {
        return Err(ExtractError::blocked("kickstarter.com"));
    }
    let mut title = title_of(&html).or_else(|| meta(&html, &["og:title", "twitter:title"]));
    if title.is_none() {
        // A sub-page (`/description`) is a fragment without a <title>: the project's own page has it.
        if let [_, creator, project, ..] = path_parts(url).as_slice() {
            if let Ok((_, root)) = http.get_text(&format!("https://www.kickstarter.com/projects/{creator}/{project}"), &[]).await {
                title = title_of(&root).or_else(|| meta(&root, &["og:title"]));
            }
        }
    }
    let title = title.or_else(|| poster(&html).1).unwrap_or_else(|| id.clone());
    let videos = video_urls(&html);
    if videos.is_empty() {
        // No video of Kickstarter's own: an embedded player, if the page has one.
        return generic::from_html(&final_url, &html);
    }
    let formats = videos
        .iter()
        .map(|(id, u)| {
            let mut f = Format::http(id, u, &crate::extract::util::url_ext(u).unwrap_or_else(|| "mp4".into()));
            f.preference = Some(match id.as_str() {
                "high" => 1,
                "base" => -1,
                _ => 0,
            });
            f
        })
        .collect();
    Ok(Extracted::Video(Media {
        id,
        title,
        extractor: "KickStarter".into(),
        webpage_url: final_url,
        description: meta(&html, &["og:description", "description"]),
        thumbnail: meta(&html, &["og:image"]).or_else(|| poster(&html).0),
        formats,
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
        assert_eq!(video_urls(html), vec![("mp4".to_string(), "https://v.kickstarter.com/a/h264_high.mp4?x=1&y=2".to_string())]);
        let now = r#"<title>Power Drive 2000 — Kickstarter</title><video><source src="https://v2.kickstarter.com/1-x/projects/1/video-2-h264_high.mp4" type='video/mp4'>
            <source src="https://v2.kickstarter.com/1-x/projects/1/video-2-h264_base.mp4" type='video/mp4'></video>"#;
        assert_eq!(title_of(now).as_deref(), Some("Power Drive 2000"));
        assert_eq!(title_of("<title>A by B &raquo; A by B &mdash; Kickstarter</title>").as_deref(), Some("A by B"));
        let v = video_urls(now);
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].0, "high");
        assert_eq!(v[1].0, "base");
        let frag = r#"<img class="has_played_hide full-width poster landscape" alt="Intersection: The Story of Josh Grant project video thumbnail" src="https://i.kickstarter.com/a.jpg?x=1&amp;y=2">"#;
        assert_eq!(poster(frag), (Some("https://i.kickstarter.com/a.jpg?x=1&y=2".into()), Some("Intersection: The Story of Josh Grant".into())));
    }
}
