//! @Scale conference events (yt-dlp's AtScaleConfEvent): `atscaleconference.com/events/<slug>`. The event page
//! lists its talks as `data-url="https://atscaleconference.com/videos/..."` attributes; each becomes a playlist
//! entry for the generic page scan (as yt-dlp hands them to its Generic extractor).

use super::common::{link, meta_any, playlist, rx};
use crate::extract::util::html_unescape;
use crate::extract::{ExtractError, Extracted, Http, Result};

fn event_id(url: &str) -> Option<String> {
    rx(r"^https?://(?:www\.)?atscaleconference\.com/events/([^/&$?#]+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    event_id(url).is_some()
}

/// The talk links of an event page, in page order, without repeats.
fn talk_links(html: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for c in rx(r#"data-url\s*=\s*"(https?://(?:www\.)?atscaleconference\.com/videos/[^"]+)""#).captures_iter(html) {
        let u = html_unescape(&c[1]);
        if !out.contains(&u) {
            out.push(u);
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = event_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(url, &[]).await?;
    let entries: Vec<_> = talk_links(&html).iter().map(|u| link(u)).collect();
    if entries.is_empty() {
        return Err(ExtractError::unavailable("@Scale: this event page lists no talk videos"));
    }
    let title = meta_any(&html, &["og:title"]).map(|t| t.trim_end_matches(" | At Scale Conferences").to_string());
    Ok(playlist("AtScaleConfEvent", &id, title, url, entries))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_links() {
        assert_eq!(event_id("https://atscaleconference.com/events/data-scale-spring-2022/").as_deref(), Some("data-scale-spring-2022"));
        assert!(matches("https://www.atscaleconference.com/events/video-scale-2021"));
        assert!(!matches("https://atscaleconference.com/videos/video-scale-2020-vmaf/"));
        let h = r#"<div data-url="https://atscaleconference.com/videos/a/"></div><div data-url = "https://www.atscaleconference.com/videos/b/"><a data-url="https://atscaleconference.com/videos/a/">"#;
        assert_eq!(talk_links(h), vec!["https://atscaleconference.com/videos/a/", "https://www.atscaleconference.com/videos/b/"]);
    }
}
