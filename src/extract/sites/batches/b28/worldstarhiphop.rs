//! WorldStarHipHop videos: the current pages (`worldstarhiphop.com/videos/<wshh id>/<slug>`, also on worldstar.com)
//! and the old `videos/video.php?v=<id>` links (read as `/videos/<id>`, which redirects to the video). The page's
//! JSON-LD `VideoObject` names the MP4; pages without one fall back to their `<video>` tags, as yt-dlp reads them.

use super::common::{html5_media, page, re, set_time};
use crate::extract::util::{json_ld, jstr, ju64, meta, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use std::sync::OnceLock;

fn video_id(url: &str) -> Option<String> {
    static OLD: OnceLock<regex::Regex> = OnceLock::new();
    static NEW: OnceLock<regex::Regex> = OnceLock::new();
    re(&OLD, r"^https?://(?:www|m)\.worldstar(?:candy|hiphop)\.com/(?:videos|android)/video\.php\?.*?\bv=([^&#]+)")
        .captures(url)
        .or_else(|| re(&NEW, r"^https?://(?:(?:www|m)\.)?worldstar(?:hiphop)?\.com/videos/(wshh[A-Za-z0-9]+)").captures(url))
        .map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn heading(html: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r#"(?s)<div class="content-heading">\s*<h1>(.*?)</h1>|<span[^>]+class="tc-sp-pinned-title">(.*?)</span>"#)
        .captures(html)
        .and_then(|c| c.get(1).or(c.get(2)))
        .map(|m| super::common::clean_html(m.as_str()))
        .filter(|t| !t.is_empty())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    // The old `video.php?v=` links now redirect to a 404; `/videos/<id>` redirects to the video's page.
    let (page_url, html) = page(http, &format!("https://worldstarhiphop.com/videos/{id}"), "WorldStarHipHop").await?;
    let ld = json_ld(&html).into_iter().find(|v| v["@type"] == "VideoObject").unwrap_or_default();
    let mut formats = Vec::new();
    if let Some(u) = jstr(&ld, &["contentUrl"]).filter(|u| u.starts_with("http")) {
        formats.push(Format::http("mp4", &u, crate::extract::util::url_ext(&u).as_deref().unwrap_or("mp4")));
    }
    let mut subtitles = Default::default();
    if formats.is_empty() {
        (formats, subtitles) = html5_media(&html, &page_url);
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("WorldStarHipHop: no video on this page"));
    }
    let mut m = Media {
        title: jstr(&ld, &["name"]).or_else(|| heading(&html)).or_else(|| meta(&html, &["og:title"])).unwrap_or_else(|| id.clone()),
        id,
        extractor: "WorldStarHipHop".into(),
        webpage_url: page_url,
        description: jstr(&ld, &["description"]).filter(|d| !d.is_empty()),
        thumbnail: ld["thumbnailUrl"].as_array().and_then(|a| a.first()).and_then(|v| v.as_str()).map(str::to_string).or_else(|| meta(&html, &["og:image"])),
        view_count: ju64(&ld, &["interactionStatistic", "userInteractionCount"]),
        formats,
        subtitles,
        ..Default::default()
    };
    set_time(&mut m, jstr(&ld, &["uploadDate"]).and_then(|d| unix_from_iso(&d)));
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(video_id("http://www.worldstarhiphop.com/videos/video.php?v=wshh6a7q1ny0G34ZwuIO").as_deref(), Some("wshh6a7q1ny0G34ZwuIO"));
        assert_eq!(video_id("http://m.worldstarhiphop.com/android/video.php?v=wshh6a7q1ny0G34ZwuIO").as_deref(), Some("wshh6a7q1ny0G34ZwuIO"));
        assert_eq!(
            video_id("https://worldstarhiphop.com/videos/wshh2eI8KF988X9xOhCq/cheap-elbow-shot-knocked-him-out-cold").as_deref(),
            Some("wshh2eI8KF988X9xOhCq")
        );
        assert!(matches("https://worldstar.com/videos/wshh2eI8KF988X9xOhCq/x"));
        assert!(!matches("https://worldstarhiphop.com/videos/page-2a4470c18e493353"));
        assert_eq!(heading(r#"<div class="content-heading"> <h1>KO <b>Of</b> The Week</h1>"#).as_deref(), Some("KO Of The Week"));
    }
}
