//! VidLii (`vidlii.com/watch?v=<id>`, `/embed?v=<id>`): the watch page's player names the MP4 sources (each checked,
//! as yt-dlp does, since some are dead) and the page carries the metadata.

use super::common::{clean_html, element_by_id, re, search};
use crate::extract::util::{html_unescape, meta, url_join};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use std::sync::OnceLock;

fn video_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?vidlii\.com/(?:watch|embed)\?.*?\bv=([0-9A-Za-z_-]{11})").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// `Nov 07, 2017` or `2017-11-07` as `YYYYMMDD`.
fn date(s: &str) -> Option<String> {
    let s = s.trim();
    if let Some(d) = crate::extract::util::date_from_iso(s) {
        return Some(d);
    }
    let months = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    let parts: Vec<&str> = s.split([' ', ',']).filter(|p| !p.is_empty()).collect();
    let [m, d, y] = parts.as_slice() else { return None };
    let m = months.iter().position(|x| m.to_ascii_lowercase().starts_with(x))? + 1;
    Some(format!("{}{m:02}{:02}", y.parse::<u32>().ok()?, d.parse::<u32>().ok()?))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let watch = format!("https://www.vidlii.com/watch?v={id}");
    let (_, page) = http.get_text(&watch, &[]).await?;
    static SRC: OnceLock<regex::Regex> = OnceLock::new();
    let mut formats = Vec::new();
    for c in re(&SRC, r#"src\s*:\s*["']((?:https?://)?[^"']+)["']"#).captures_iter(&page) {
        let src = url_join(&watch, &c[1]);
        if !src.contains(".mp4") {
            continue;
        }
        let height = search(&src, &[r"(\d+)\.mp4"]).and_then(|h| h.parse::<u32>().ok()).filter(|h| *h <= 4320).unwrap_or(360);
        let ok = http.client().head(&src).header("User-Agent", &http.user_agent).send().await.is_ok_and(|r| r.status().is_success());
        if ok && !formats.iter().any(|f: &Format| f.url == src) {
            let mut f = Format::http(&format!("{height}p"), &src, "mp4");
            f.height = Some(height);
            formats.push(f);
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("VidLii: no playable video (removed, or its files are gone)"));
    }
    let title = search(&page, &[r"<h1>([^<]+)</h1>", r"<title>([^<]+) - VidLii<"]).map(|t| html_unescape(t.trim())).unwrap_or(id.clone());
    let description = meta(&page, &["description", "twitter:description"]).or_else(|| element_by_id(&page, "des_text").map(|d| clean_html(&d))).filter(|d| !d.is_empty());
    let thumbnail = meta(&page, &["twitter:image"]).or_else(|| search(&page, &[r#"img\s*:\s*["']([^"']+)["']"#]).map(|t| url_join(&watch, &t)));
    let uploader = search(&page, &[r#"<div[^>]+class=["']wt_person[^>]+>\s*<a[^>]+\bhref=["']/user/[^>]+>([^<]+)"#]).map(|u| html_unescape(u.trim()));
    let num = |pats: &[&str]| search(&page, pats).and_then(|n| n.replace(',', "").parse::<u64>().ok());
    let category = search(&page, &[r"<div>Category\s*:\s*</div>\s*<div>\s*<a[^>]+>([^<]+)"]).map(|c| html_unescape(c.trim()));
    static TAG: OnceLock<regex::Regex> = OnceLock::new();
    let mut tags: Vec<String> = re(&TAG, r#"<a[^>]+\bhref=["']/results\?.*?q=[^>]*>([^<]+)"#)
        .captures_iter(&page)
        .map(|c| html_unescape(c[1].trim()))
        .filter(|t| !t.is_empty())
        .collect();
    tags.dedup();
    if let Some(c) = category {
        tags.insert(0, c);
    }
    Ok(Extracted::Video(Media {
        id,
        title,
        extractor: "VidLii".into(),
        webpage_url: watch,
        description,
        uploader_id: uploader.clone(),
        uploader,
        upload_date: meta(&page, &["datePublished"]).or_else(|| search(&page, &[r"<date>([^<]+)"])).and_then(|d| date(&d)),
        duration: meta(&page, &["video:duration"]).and_then(|d| d.parse().ok()).or_else(|| num(&[r"duration\s*:\s*(\d+)"]).map(|d| d as f64)),
        view_count: num(&[r"<strong>([,0-9]+)</strong> views", r"Views\s*:\s*<strong>([,0-9]+)</strong>"]),
        thumbnail,
        tags,
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_dates() {
        assert_eq!(video_id("https://www.vidlii.com/watch?v=tJluaH4BJ3v").as_deref(), Some("tJluaH4BJ3v"));
        assert_eq!(video_id("https://www.vidlii.com/embed?v=tJluaH4BJ3v&a=0").as_deref(), Some("tJluaH4BJ3v"));
        assert!(!matches("https://www.vidlii.com/user/x"));
        assert_eq!(date("Nov 07, 2017").as_deref(), Some("20171107"));
        assert_eq!(date("2017-11-07").as_deref(), Some("20171107"));
    }
}
