//! XNXX (`www.xnxx.com/video-<id>/<slug>`, `video.xnxx.com/video<id>/`, `xnxx3.com`), as yt-dlp's XNXX extractor:
//! the page's `setVideoUrlLow/High/HLS(...)` player calls hold the files.

use super::common::{fetch, height_of, media, rx, search, str_to_int, unescape};
use crate::extract::util::{abs_url, meta};
use crate::extract::{ExtractError, Extracted, Format, Http, Result};

fn video_id(url: &str) -> Option<String> {
    rx(r"^https?://(?:video|www)\.xnxx3?\.com/video-?([0-9a-z]+)/").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let page_url = url.replacen("http://", "https://", 1);
    let (final_url, page) = fetch(http, "XNXX", &page_url, &[]).await?;
    let title = meta(&page, &["og:title"])
        .map(|t| unescape(&t))
        .or_else(|| search(&page, &[r#"setVideoTitle\s*\(\s*'((?:[^'\\]|\\.)+)'"#, r#"setVideoTitle\s*\(\s*"((?:[^"\\]|\\.)+)""#]))
        .ok_or_else(|| ExtractError::parse("XNXX: no title"))?;
    let mut formats = Vec::new();
    for c in rx(r#"setVideo(?:Url(Low|High)|HLS)\s*\(\s*["']((?:https?:)?//.+?)["']"#).captures_iter(&page) {
        let u = abs_url(&c[2]);
        if crate::extract::util::url_ext(&u).as_deref() == Some("m3u8") {
            let mut f = Format::hls("hls", &u);
            f.preference = Some(1);
            formats.push(f);
        } else {
            let id = c.get(1).map(|m| m.as_str().to_ascii_lowercase()).unwrap_or_else(|| "mp4".into());
            let mut f = Format::http(&id, &u, "mp4");
            f.preference = Some(if id == "low" { -1 } else { 0 });
            f.height = height_of(&u);
            formats.push(f);
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("XNXX: the page has no video files"));
    }
    let mut m = media("xnxx", &id, &title, &final_url);
    m.duration = meta(&page, &["og:duration"]).and_then(|d| d.parse().ok());
    m.thumbnail = meta(&page, &["og:image"]).or_else(|| search(&page, &[r#"setThumbUrl\(\s*["']([^"']+)"#]));
    m.view_count = search(&page, &[r#"id=["']nb-views-number[^>]+>([\d,.]+)"#]).and_then(|v| str_to_int(&v));
    m.formats = formats;
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(video_id("http://www.xnxx.com/video-55awb78/skyrim_test_video").as_deref(), Some("55awb78"));
        assert_eq!(video_id("http://video.xnxx.com/video1135332/lida_naked").as_deref(), Some("1135332"));
        assert!(matches("http://www.xnxx3.com/video-55awb78/"));
        assert!(!matches("https://www.xnxx.com/search/foo"));
        assert!(!matches("https://www.xnxx.com/video-55awb78"));
    }
}
