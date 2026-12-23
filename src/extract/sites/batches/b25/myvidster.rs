//! MyVidster (`myvidster.com/video/<id>/<slug>`): a bookmark of a video hosted elsewhere (YouTube, xHamster, ...);
//! the page's `rel="videolink"` link is extracted instead.

use super::common::search;
use crate::extract::util::html_unescape;
use crate::extract::{ExtractError, Extracted, Http, Result};

fn video_id(url: &str) -> Option<String> {
    search(url, &[r"^https?://(?:www\.)?myvidster\.com/video/(\d+)"])
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn video_link(page: &str) -> Option<String> {
    search(page, &[r#"rel="videolink" href="([^"]+)">"#, r#"rel="videolink" href="(.*)">"#]).map(|u| html_unescape(&u))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http.get_text(url, &[]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("MyVidster: no such video"),
        _ => e,
    })?;
    let link = video_link(&page).ok_or_else(|| ExtractError::parse("MyVidster: no video link in the page"))?;
    Ok(Extracted::Url { url: link })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_link() {
        assert_eq!(video_id("http://www.myvidster.com/video/32059805/Hot_chemistry_with_raw_love_making").as_deref(), Some("32059805"));
        assert!(video_id("https://www.myvidster.com/channel/1/x").is_none());
        let p = r#"<a rel="videolink" href="https://www.youtube.com/watch?v=eGI9JDw-b_k&amp;t=1">x</a>"#;
        assert_eq!(video_link(p).as_deref(), Some("https://www.youtube.com/watch?v=eGI9JDw-b_k&t=1"));
    }
}
