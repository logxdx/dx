//! Harpodeon silent films (yt-dlp's Harpodeon, `harpodeon.com/video|preview/<title>/<id>`): the player script names
//! a stream base (`hpBase('...')`) and the file with its resolution (`hpInjectVideo('<id>','<height>',...)`), an MP4
//! played with the page as Referer. Full films need a purchase; previews and free films play.

use super::common::{clean_html, page, re};
use crate::extract::util::meta;
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use std::sync::OnceLock;

const SITE: &str = "Harpodeon";

fn video_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    Some(re(&RE, r"^https?://(?:www\.)?harpodeon\.com/(?:video|preview)/\w+/(\d+)").captures(url)?[1].to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// (title, creator, release year) from the film's heading: `<h2>Title</h2><p>(Studio, 1915)</p>`.
fn heading(html: &str) -> (Option<String>, Option<String>, Option<String>) {
    static OLD: OnceLock<regex::Regex> = OnceLock::new();
    static H2: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&OLD, r"<div[^>]+videoInfo[^<]*<h2[^>]*>([^>]+)</h2>(?:\s*<p[^>]*>\((.+),\s*)?(\d{4})?")
        .captures(html)
        .or_else(|| re(&H2, r"<h2[^>]*>([^<]+)</h2>(?:\s*<p[^>]*>\((.+?),\s*)?(\d{4})?").captures(html));
    match c {
        Some(c) => (
            Some(clean_html(&c[1])).filter(|t| !t.is_empty()),
            c.get(2).map(|m| clean_html(m.as_str())),
            c.get(3).map(|m| m.as_str().to_string()),
        ),
        None => (None, None, None),
    }
}

/// The MP4 link: `<hpBase><file>_<resolution>.mp4`, and its height.
fn video_url(html: &str) -> Option<(String, Option<u32>)> {
    static BASE: OnceLock<regex::Regex> = OnceLock::new();
    static INJECT: OnceLock<regex::Regex> = OnceLock::new();
    let base = re(&BASE, r#"hpBase\(\s*["']([^"']+)"#).captures(html)?[1].to_string();
    let c = re(&INJECT, r#"hpInjectVideo\(['"](\w+)['"],\s*['"](\d+)['"]"#).captures(html)?;
    Some((format!("{base}{}_{}.mp4", &c[1], &c[2]), c[2].parse().ok()))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = page(http, url, SITE).await?;
    let (u, height) = video_url(&html).ok_or_else(|| ExtractError::unavailable(format!("{SITE}: no playable video on this page (full films need a purchase)")))?;
    // The release year has no field of its own here (dx's info has no `release_year`).
    let (title, creator, _year) = heading(&html);
    let mut f = Format::http("mp4", &u, "mp4").header("Referer", url);
    f.height = height;
    Ok(Extracted::Video(Media {
        title: title
            .or_else(|| crate::extract::util::html_title(&html).map(|t| t.trim_start_matches("Harpodeon - ").trim_end_matches(" | Video").to_string()))
            .unwrap_or_else(|| id.clone()),
        id,
        extractor: "Harpodeon".into(),
        webpage_url: url.to_string(),
        description: meta(&html, &["description"]),
        uploader: creator,
        formats: vec![f],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_page() {
        assert_eq!(video_id("https://www.harpodeon.com/video/The_Smoking_Out_of_Bella_Butts/268068288").as_deref(), Some("268068288"));
        assert_eq!(video_id("https://www.harpodeon.com/preview/Behind_the_Screen/421838710").as_deref(), Some("421838710"));
        assert!(!matches("https://www.harpodeon.com/film/Behind_the_Screen/421838710"));
        let html = r#"<h2 class="serif italic center" style="margin-bottom:0px;">The Smoking Out of Bella Butts</h2>
<p class="serif center" style="margin-top:0px;">(Vitagraph Company of America, 1915)</p>
<script>hpBase('https://www.harpodeon.com/40qG5FQ/stream_A_');hpInjectVideo('268068288','480',0)</script>"#;
        assert_eq!(heading(html), (Some("The Smoking Out of Bella Butts".into()), Some("Vitagraph Company of America".into()), Some("1915".into())));
        assert_eq!(video_url(html), Some(("https://www.harpodeon.com/40qG5FQ/stream_A_268068288_480.mp4".into(), Some(480))));
    }
}
