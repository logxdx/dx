//! Gaskrank.tv motorbike videos (`gaskrank.tv/tv/<category>/<slug>.htm`): the page's video.js player lists the MP4
//! files (480p, 720p) on `movies.gaskrank.tv`; the "Video von: ... | vom: DD.MM.YYYY" line names uploader and date.

use super::common::{html5_formats, re, search, search_html};
use crate::extract::util::{html_title, meta};
use crate::extract::{ExtractError, Extracted, Http, Media, Result};
use std::sync::OnceLock;

fn parse_url(url: &str) -> Option<(String, String)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"^https?://(?:www\.)?gaskrank\.tv/tv/([^/]+)/([^/]+)\.htm").captures(url)?;
    Some((c[1].to_string(), c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    parse_url(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (category, display_id) = parse_url(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page, html) = http.get_text(url, &[]).await?;
    let mut formats = html5_formats(&page, &html);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Gaskrank: no video on this page"));
    }
    for f in &mut formats {
        if let Some(h) = f.height {
            f.format_id = format!("{h}p");
        }
    }
    let id = search(&html, &[r"https?://movies\.gaskrank\.tv/([^-]*?)(?:-[^\.]*)?\.mp4"]).unwrap_or_else(|| display_id.clone());
    let by = regex::Regex::new(r"Video von:\s*([^|]*?)\s*\|\s*vom:\s*(\d\d)\.(\d\d)\.(\d{4})").ok().and_then(|r| r.captures(&html));
    let view_count = search(&html, &[r#"class\s*=\s*"gkRight"(?:[^>]*>\s*<[^>]*)*icon-eye-open(?:[^>]*>\s*<[^>]*)*>\s*([0-9\.]*)"#])
        .and_then(|v| v.replace('.', "").parse().ok());
    let tags = regex::Regex::new(r#"/tv/tags/[^/]+/"\s*>([^<]*?)<"#)
        .map(|r| r.captures_iter(&html).map(|c| c[1].trim().to_string()).filter(|t| !t.is_empty()).collect())
        .unwrap_or_default();
    Ok(Extracted::Video(Media {
        id,
        title: meta(&html, &["og:title", "title"]).or_else(|| html_title(&html)).unwrap_or_else(|| display_id.clone()),
        extractor: "gaskrank".into(),
        webpage_url: page,
        uploader_id: by.as_ref().map(|c| c[1].to_string()).filter(|s| !s.is_empty()),
        upload_date: by.as_ref().map(|c| format!("{}{}{}", &c[4], &c[3], &c[2])),
        thumbnail: meta(&html, &["og:image"]).or_else(|| search_html(&html, &[r#"<video[^>]+poster="([^"]+)""#])),
        description: meta(&html, &["og:description", "description"]),
        view_count,
        tags: [vec![category], tags].concat(),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(
            parse_url("http://www.gaskrank.tv/tv/racing/isle-of-man-tt-2011-michael-du-15920.htm"),
            Some(("racing".into(), "isle-of-man-tt-2011-michael-du-15920".into()))
        );
        assert!(!matches("https://www.gaskrank.tv/tv/racing/"));
    }
}
