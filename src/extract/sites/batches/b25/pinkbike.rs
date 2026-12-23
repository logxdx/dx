//! Pinkbike videos (`pinkbike.com/video/<id>/`, and the old `es.pinkbike.org/i/kvid/kvid-y5.swf?id=<id>` player): the
//! page's `data-quality` sources (one MP4 per height) with title, uploader, date, location and counts. Pinkbike's
//! Cloudflare answers some networks with a block page ("Attention Required!"), which is reported as BLOCKED.

use super::common::{clean_html, media, rx, search, str_to_int};
use crate::extract::util::{html_unescape, meta};
use crate::extract::{ExtractError, Extracted, Format, Http, Result};

fn video_id(url: &str) -> Option<String> {
    search(url, &[r"^https?://(?:(?:www\.)?pinkbike\.com/video/|es\.pinkbike\.org/i/kvid/kvid-y5\.swf\?id=)([0-9]+)"])
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn formats(page: &str) -> Vec<Format> {
    let mut out = Vec::new();
    for c in rx(r#"data-quality=(\\?["'])(.+?)\\?["'][^>]+src=\\?["'](.+?)\\?["']"#).captures_iter(page) {
        let (fid, src) = (&c[2], c[3].replace("\\/", "/"));
        let mut f = Format::http(fid, &html_unescape(&src), "mp4");
        f.height = search(fid, &[r"^(\d+)[pP]$"]).and_then(|h| h.parse().ok());
        out.push(f);
    }
    out
}

/// `MM-DD-YYYY ...`, `YYYY-MM-DD ...` or `Mon D, YYYY` dates as `YYYYMMDD`.
fn date(s: &str) -> Option<String> {
    if let Some(c) = rx(r"(\d{4})-(\d{2})-(\d{2})").captures(s) {
        return Some(format!("{}{}{}", &c[1], &c[2], &c[3]));
    }
    if let Some(c) = rx(r"(\d{1,2})[-/](\d{1,2})[-/](\d{4})").captures(s) {
        return Some(format!("{}{:0>2}{:0>2}", &c[3], &c[1], &c[2]));
    }
    let c = rx(r"(?i)\b(jan|feb|mar|apr|may|jun|jul|aug|sep|oct|nov|dec)[a-z]*\.?\s+(\d{1,2}),?\s+(\d{4})").captures(s)?;
    let m = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"].iter().position(|x| c[1].eq_ignore_ascii_case(x))? + 1;
    Some(format!("{}{m:02}{:0>2}", &c[3], &c[2]))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let page_url = format!("https://www.pinkbike.com/video/{id}/");
    let (_, page) = http.get_text(&page_url, &[]).await.map_err(|e| match e.code {
        "HTTP_FORBIDDEN" => ExtractError::blocked("pinkbike.com"),
        _ => e,
    })?;
    let fmts = formats(&page);
    if fmts.is_empty() {
        return Err(ExtractError::unavailable("Pinkbike: no video sources in the page"));
    }
    let title = meta(&page, &["og:title"]).map(|t| t.trim_end_matches(" Video - Pinkbike").to_string()).unwrap_or_else(|| id.clone());
    let mut m = media("Pinkbike", &id, &title, &page_url);
    m.description = search(&page, &[r#"(?s)id="media-description"[^>]*>(.+?)<"#])
        .map(|d| clean_html(&d))
        .filter(|d| !d.is_empty())
        .or_else(|| meta(&page, &["og:description"]).map(|d| d.strip_prefix(&format!("{title}. ")).map(str::to_string).unwrap_or(d)));
    m.thumbnail = meta(&page, &["og:image"]);
    m.duration = meta(&page, &["video:duration"]).and_then(|d| d.parse().ok());
    m.uploader = search(&page, &[r#"<a[^>]+\brel=["']author[^>]+>([^<]+)"#]).map(|u| html_unescape(u.trim()));
    m.upload_date = search(&page, &[r#"class="fullTime"[^>]+title="([^"]+)""#]).and_then(|d| date(&d));
    let count = |label: &str| search(&page, &[&format!(r#"<span[^>]+class="stat-num"[^>]*>([\d,.]+)</span>\s*<span[^>]+class="stat-label"[^>]*>{label}"#)]).and_then(|s| str_to_int(&s));
    m.view_count = count("Views");
    m.formats = fmts;
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_page() {
        assert_eq!(video_id("http://www.pinkbike.com/video/402811/").as_deref(), Some("402811"));
        assert_eq!(video_id("http://es.pinkbike.org/i/kvid/kvid-y5.swf?id=406629").as_deref(), Some("406629"));
        assert!(video_id("https://www.pinkbike.com/news/x/").is_none());
        let page = r#"<source data-quality="1080p" type="video/mp4" src="https://ep1.pinkbike.org/p6pb1/1080.mp4"><source data-quality=\"720p\" type=\"video/mp4\" src=\"https:\/\/ep1.pinkbike.org\/720.mp4\">"#;
        let f = formats(page);
        assert_eq!(f.len(), 2);
        assert_eq!((f[0].height, f[0].url.as_str()), (Some(1080), "https://ep1.pinkbike.org/p6pb1/1080.mp4"));
        assert_eq!((f[1].height, f[1].url.as_str()), (Some(720), "https://ep1.pinkbike.org/720.mp4"));
        assert_eq!(date("Apr 6, 2015 at 9:44").as_deref(), Some("20150406"));
        assert_eq!(date("04-06-2015 09:44:00").as_deref(), Some("20150406"));
    }
}
