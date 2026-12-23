//! XXXYMovies (`xxxymovies.com/videos/<id>/<slug>/`): the page's player config gives the MP4; title, duration,
//! views, likes and categories come from the page.

use super::common::{media, rx, search, str_to_int};
use crate::extract::util::{html_unescape, meta, parse_duration};
use crate::extract::{ExtractError, Extracted, Format, Http, Result};

fn ids(url: &str) -> Option<(String, String)> {
    let c = rx(r"^https?://(?:www\.)?xxxymovies\.com/videos/(\d+)/([^/?#]+)").captures(url)?;
    Some((c[1].to_string(), c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    ids(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (id, _slug) = ids(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http.get_text(url, &[]).await?;
    let file = search(&page, &[r"video_url\s*:\s*'([^']+)'"]).ok_or_else(|| ExtractError::unavailable("XXXYMovies: no video link on the page"))?;
    let title = search(&page, &[r#"<div[^>]+\bclass="block_header"[^>]*>\s*<h1>([^<]+)<"#, r"<title>(.*?)\s*-\s*(?:XXXYMovies\.com|XXX\s+Movies)</title>"])
        .map(|t| html_unescape(t.trim()))
        .ok_or_else(|| ExtractError::parse("XXXYMovies: no title on the page"))?;
    let mut m = media("XXXYMovies", &id, &title, url);
    m.formats = vec![Format::http("mp4", &file, "mp4")];
    m.thumbnail = search(&page, &[r"preview_url\s*:\s*'([^']+)'"]);
    m.tags = meta(&page, &["keywords"]).map(|k| k.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()).unwrap_or_default();
    m.duration = search(&page, &[r"<span>Duration:</span>\s*(\d+:\d+)"]).and_then(|d| parse_duration(&d));
    m.view_count = search(&page, &[r#"<div class="video_views">\s*(\d+)"#]).and_then(|v| str_to_int(&v));
    m.like_count = search(&page, &[r">\s*Likes? <b>\((\d+)\)"]).and_then(|v| str_to_int(&v));
    m.age_limit = Some(18);
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(ids("http://xxxymovies.com/videos/138669/ecstatic-orgasm-sofcore/"), Some(("138669".into(), "ecstatic-orgasm-sofcore".into())));
        assert!(ids("https://xxxymovies.com/videos/138669/").is_none());
        assert!(ids("https://xxxymovies.com/categories/solo/").is_none());
    }
}
