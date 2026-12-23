//! CGTN news videos (`news.cgtn.com/news/<yyyy-mm-dd>/<slug>-<id>/index.html`): the page's `data-video` HLS link and
//! its Open Graph metadata.

use crate::extract::util::{date_from_unix, host, html_unescape, meta};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn video_id(url: &str) -> Option<String> {
    if host(url) != "news.cgtn.com" {
        return None;
    }
    let re = crate::extract::util::regex_cached(r"^https?://news\.cgtn\.com/news/[0-9]{4}-[0-9]{2}-[0-9]{2}/[a-zA-Z0-9-]+-([a-zA-Z0-9-]+)/index\.html").ok()?;
    let c = re.captures(url)?;
    // yt-dlp's id group is the last `-` separated part of the slug.
    let slug = c.get(1)?.as_str();
    Some(slug.rsplit('-').next().unwrap_or(slug).to_string())
}

/// Seconds since 1970 of CGTN's `11:30, 06-Jun-2021` (Beijing time).
fn parse_date(s: &str) -> Option<i64> {
    let c = crate::extract::util::regex_cached(r"(\d{1,2}):(\d{2}),\s*(\d{1,2})-([A-Za-z]{3})-(\d{4})").ok()?.captures(s)?;
    let months = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    let m = months.iter().position(|x| x.eq_ignore_ascii_case(&c[4]))? + 1;
    let iso = format!("{}-{m:02}-{:02}T{:02}:{}:00+08:00", &c[5], c[3].parse::<u32>().ok()?, c[1].parse::<u32>().ok()?, &c[2]);
    crate::extract::util::unix_from_iso(&iso)
}

fn grab(html: &str, re: &str) -> Option<String> {
    crate::extract::util::regex_cached(re).ok()?.captures(html).map(|c| html_unescape(c[1].trim())).filter(|s| !s.is_empty())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(url, &[]).await?;
    let m3u8 = grab(&html, r#"data-video ?="([^"]+m3u8)""#).ok_or_else(|| ExtractError::unavailable("CGTN: no video on this page"))?;
    let ts = grab(&html, r#"(?s)<span class="date">\s*(.+?)\s*</span>"#).and_then(|d| parse_date(&d));
    let category = grab(&html, r#"(?s)<span class="section">\s*(.+?)\s*</span>"#);
    let author = grab(&html, r#"(?s)<div class="news-author-name">\s*(.+?)\s*</div>"#);
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: meta(&html, &["og:title"]).unwrap_or_else(|| id.clone()),
        extractor: "CGTN".into(),
        webpage_url: url.to_string(),
        description: meta(&html, &["og:description"]),
        thumbnail: meta(&html, &["og:image"]),
        uploader: author,
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        tags: category.into_iter().collect(),
        formats: vec![Format::hls("hls", &m3u8)],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids() {
        assert_eq!(
            video_id("https://news.cgtn.com/news/2021-03-09/Up-and-Out-of-Poverty-Ep-1-A-solemn-promise-YuOUaOzGQU/index.html").as_deref(),
            Some("YuOUaOzGQU")
        );
        assert_eq!(
            video_id("https://news.cgtn.com/news/2021-06-06/China-Indonesia-vow-to-further-deepen-maritime-cooperation-10REvJCewCY/index.html").as_deref(),
            Some("10REvJCewCY")
        );
        assert!(video_id("https://news.cgtn.com/news/").is_none());
    }

    #[test]
    fn dates() {
        assert_eq!(parse_date("11:30, 06-Jun-2021"), Some(1622950200));
    }
}
