//! Ride Home podcast articles (`www.ridehome.info/show/<show>/<episode>/`): the page's `iframeContainer` blocks embed
//! ART19 episode players (`data-src`), listed for dx's ART19 extractor.

use super::common::{attr, elements_by_class, re};
use crate::extract::util::host;
use crate::extract::{Entry, ExtractError, Extracted, Http, Playlist, Result};
use std::sync::OnceLock;

fn article_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?ridehome\.info/show/[\w-]+/([\w-]+)/?(?:$|[?#])").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    article_id(url).is_some()
}

/// An ART19 player or episode link (what yt-dlp's ART19 extractor takes).
fn is_art19(u: &str) -> bool {
    matches!(host(u).as_str(), "art19.com" | "rss.art19.com") && (u.contains("/episodes/") || u.contains("/shows/"))
}

fn art19_links(html: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for (tag, _) in elements_by_class(html, "iframeContainer") {
        if let Some(src) = attr(&tag, "data-src").filter(|s| is_art19(s)) {
            if !out.contains(&src) {
                out.push(src);
            }
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = article_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(url, &[]).await?;
    let links = art19_links(&html);
    if links.is_empty() {
        return Err(ExtractError::unavailable("Ride Home: no episode player on this page"));
    }
    Ok(Extracted::Playlist(Playlist {
        id: id.clone(),
        title: id,
        extractor: "RideHome".into(),
        webpage_url: url.to_string(),
        uploader: None,
        entries: links.into_iter().map(|u| Entry { url: u, ..Default::default() }).collect(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_page() {
        assert_eq!(
            article_id("https://www.ridehome.info/show/techmeme-ride-home/thu-1228-will-2024-be-the-year/").as_deref(),
            Some("thu-1228-will-2024-be-the-year")
        );
        assert!(!matches("https://www.ridehome.info/show/techmeme-ride-home/"));
        let html = r#"<div class="iframeContainer x" data-src="https://art19.com/shows/techmeme-ride-home/episodes/540e5493-9fe6-4c14-a488-dc508d8794b2/embed?theme=light"></div>
            <div class="iframeContainer" data-src="https://www.youtube.com/embed/x"></div>"#;
        assert_eq!(art19_links(html), vec!["https://art19.com/shows/techmeme-ride-home/episodes/540e5493-9fe6-4c14-a488-dc508d8794b2/embed?theme=light"]);
    }
}
