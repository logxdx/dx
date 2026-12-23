//! CTS News 華視新聞 (`news.cts.com.tw/<src>/<section>/<yyyymm>/<id>.html`): the article's own video, today a YouTube
//! player (`news-detail-video-frame`), formerly a CTSPlayer clip (hidden `get_id`, the MP4 feed's `source_url`).
//! The sidebar's 24-hour live channel embed is not the article's video and is ignored.

use super::common::cap;
use crate::extract::util::{jstr, meta};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

fn news_id(url: &str) -> Option<String> {
    cap(r"^https?://news\.cts\.com\.tw/[a-z]+/[a-z]+/\d+/(\d+)\.html", url, "")
}

pub fn matches(url: &str) -> bool {
    news_id(url).is_some()
}

/// The article's YouTube video id (its `news-detail-video-frame` player).
fn article_youtube(html: &str) -> Option<String> {
    cap(r#"<iframe[^>]+class="[^"]*news-detail-video-frame[^"]*"[^>]+src="(?:https?:)?//www\.youtube(?:-nocookie)?\.com/embed/([\w-]{11})"#, html, "")
        .or_else(|| cap(r#"<iframe[^>]+src="(?:https?:)?//www\.youtube(?:-nocookie)?\.com/embed/([\w-]{11})[^"]*"[^>]+class="[^"]*news-detail-video-frame"#, html, ""))
}

/// `2015/01/29 15:58` (Taiwan time) as a Unix time.
fn timestamp(html: &str) -> Option<i64> {
    let d = cap(r"(\d{4}/\d{2}/\d{2} \d{2}:\d{2})", html, "")?;
    crate::extract::util::unix_from_iso(&format!("{}T{}:00+08:00", d[..10].replace('/', "-"), &d[11..]))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = news_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(url, &[]).await?;
    let get_id = cap(r#"<input[^>]+name=["']get_id["'][^>]+value=["']([^"']+)"#, &html, "")
        .or_else(|| cap(r#"<input[^>]+value=["']([^"']+)["'][^>]+name=["']get_id["']"#, &html, ""));
    if let Some(gid) = get_id {
        let feed = http.get_json(&format!("http://news.cts.com.tw/action/test_mp4feed.php?news_id={gid}"), &[]).await?;
        let src = jstr(&feed, &["source_url"]).ok_or_else(|| ExtractError::unavailable("CTS News: no video file"))?;
        let ts = timestamp(&html);
        return Ok(Extracted::Video(Media {
            id: gid,
            title: meta(&html, &["title", "og:title"]).unwrap_or(id),
            extractor: "CtsNews".into(),
            webpage_url: url.to_string(),
            description: meta(&html, &["description", "og:description"]).filter(|d| !d.is_empty()),
            thumbnail: meta(&html, &["image", "og:image"]),
            timestamp: ts,
            upload_date: ts.map(crate::extract::util::date_from_unix),
            formats: vec![Format::http("http", &src, "mp4")],
            ..Default::default()
        }));
    }
    match article_youtube(&html) {
        Some(yt) => Ok(Extracted::Url { url: format!("https://www.youtube.com/watch?v={yt}") }),
        None => Err(ExtractError::unavailable("CTS News: this article has no video")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parsing() {
        assert_eq!(news_id("http://news.cts.com.tw/cts/international/201501/201501291578109.html").as_deref(), Some("201501291578109"));
        assert!(!matches("https://news.cts.com.tw/"));
        let html = r#"<iframe src="https://www.youtube.com/embed/wM0g8EoUZ_E?rel=0" title="CTS News 24 小時直播"></iframe>
            <iframe class="news-detail-video-frame" src="https://www.youtube.com/embed/QipO4XWUmIc?rel=0" title="x"></iframe>"#;
        assert_eq!(article_youtube(html).as_deref(), Some("QipO4XWUmIc"));
        assert_eq!(article_youtube(r#"<iframe src="https://www.youtube.com/embed/wM0g8EoUZ_E"></iframe>"#), None);
        assert_eq!(timestamp("x 2015/01/29 15:58 y"), Some(1422518280));
    }
}
