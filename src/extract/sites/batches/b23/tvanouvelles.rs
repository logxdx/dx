//! TVA Nouvelles: videos (`tvanouvelles.ca/videos/<Brightcove id>`, played by dx's Brightcove extractor) and articles
//! (any other page of the site: a playlist of the videos it embeds, `data-video-id`).

use super::common::{brightcove_link, page, re};
use crate::extract::util::{meta, path_parts};
use crate::extract::{Entry, ExtractError, Extracted, Http, Playlist, Result};
use std::sync::OnceLock;

fn video_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?tvanouvelles\.ca/videos/(\d+)").captures(url).map(|c| c[1].to_string())
}

/// The article slug: the last part of a link with at least one directory (`tvanouvelles.ca/<...>/<slug>`).
fn article_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    if video_id(url).is_some() || !re(&RE, r"^https?://(?:www\.)?tvanouvelles\.ca/(?:[^/?#]+/)+[^/?#&]+").is_match(url) {
        return None;
    }
    path_parts(url).last().cloned()
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some() || article_id(url).is_some()
}

fn video_ids(html: &str) -> Vec<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let mut out: Vec<String> = Vec::new();
    for c in re(&RE, r#"data-video-id=["']?(\d+)"#).captures_iter(html) {
        if !out.contains(&c[1].to_string()) {
            out.push(c[1].to_string());
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(id) = video_id(url) {
        return Ok(Extracted::Url { url: brightcove_link("1741764581", "default", &id) });
    }
    let slug = article_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = page(http, url, "TVA Nouvelles").await?;
    let entries = video_ids(&html)
        .into_iter()
        .map(|id| Entry { url: format!("https://www.tvanouvelles.ca/videos/{id}"), id: Some(id), ..Default::default() })
        .collect();
    Ok(Extracted::Playlist(Playlist {
        id: slug.clone(),
        title: meta(&html, &["og:title"]).unwrap_or(slug),
        extractor: "TVANouvellesArticle".into(),
        webpage_url: url.into(),
        entries,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(video_id("http://www.tvanouvelles.ca/videos/5117035533001").as_deref(), Some("5117035533001"));
        assert_eq!(article_id("http://www.tvanouvelles.ca/2016/11/17/des-policiers-qui-ont-la-meche-un-peu-courte").as_deref(), Some("des-policiers-qui-ont-la-meche-un-peu-courte"));
        assert!(article_id("http://www.tvanouvelles.ca/videos/5117035533001").is_none());
        assert!(!matches("http://www.tvanouvelles.ca/"));
        assert!(!matches("http://www.tvanouvelles.ca/regional"));
        assert_eq!(video_ids(r#"<div data-video-id="1"></div><div data-video-id='2'><div data-video-id=1>"#), vec!["1", "2"]);
    }
}
