//! Cracked videos (`cracked.com/video_<id>_<slug>.html`): a YouTube embed (handed to dx's YouTube extractor) or the
//! site's own MP4 (`CK_vidSrc`, or the page's `<video src>`).

use super::common::{page, re, set_time};
use crate::extract::util::{html_unescape, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use std::sync::OnceLock;

fn video_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?cracked\.com/video_(\d+)_[\da-z-]+\.html").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn youtube(html: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r#"(?:https?:)?//(?:www\.)?(?:youtube(?:-nocookie)?\.com/(?:embed/|v/|watch\?v=)|youtu\.be/)([\w-]{11})"#)
        .captures(html)
        .map(|c| format!("https://www.youtube.com/watch?v={}", &c[1]))
}

fn first(html: &str, pats: &[&str]) -> Option<String> {
    pats.iter().find_map(|p| regex::Regex::new(p).ok()?.captures(html).map(|c| html_unescape(c[1].trim())))
}

/// (width, height) from a `_<w>X<h>.mp4` file name.
fn size(u: &str) -> Option<(u32, u32)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"_(\d+)X(\d+)\.mp4$").captures(u)?;
    Some((c[1].parse().ok()?, c[2].parse().ok()?))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = page(http, url, "Cracked").await?;
    if let Some(yt) = youtube(&html) {
        return Ok(Extracted::Url { url: yt });
    }
    let src = first(&html, &[r#"var\s+CK_vidSrc\s*=\s*"([^"]+)""#, r#"<video\s+src="([^"]+)""#])
        .ok_or_else(|| ExtractError::unavailable("Cracked: no video on this page"))?;
    let mut f = Format::http("mp4", &src, "mp4");
    if let Some((w, h)) = size(&src) {
        f.width = Some(w);
        f.height = Some(h);
    }
    let mut m = Media {
        id: id.clone(),
        title: first(&html, &[r#"property="?og:title"?\s+content="([^"]+)""#, r#"class="?title"?>([^<]+)"#]).unwrap_or(id),
        extractor: "Cracked".into(),
        webpage_url: url.into(),
        description: first(&html, &[r#"name="?(?:og:)?description"?\s+content="([^"]+)""#]),
        view_count: first(&html, &[r#"<span\s+class="?views"? id="?viewCounts"?>([\d,.]+) Views</span>"#]).and_then(|v| v.replace([',', '.'], "").parse().ok()),
        formats: vec![f],
        ..Default::default()
    };
    // `"date": "2014-07-10T01:00:00-07:00"`, read without its zone as yt-dlp does.
    let ts = first(&html, &[r#""date"\s*:\s*"([^"]+)""#]).filter(|d| d.len() > 6).and_then(|d| unix_from_iso(&d[..d.len() - 6]));
    set_time(&mut m, ts);
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_page() {
        assert_eq!(video_id("http://www.cracked.com/video_19070_if-animal-actors-got-e21-true-hollywood-stories.html").as_deref(), Some("19070"));
        assert!(!matches("http://www.cracked.com/article_1_x.html"));
        assert_eq!(youtube(r#"<iframe src="//www.youtube.com/embed/EjI00A3rZD0?rel=0">"#).as_deref(), Some("https://www.youtube.com/watch?v=EjI00A3rZD0"));
        assert_eq!(size("https://x/a_640X360.mp4"), Some((640, 360)));
        assert_eq!(first(r#"var CK_vidSrc = "https://x/a.mp4";"#, &[r#"var\s+CK_vidSrc\s*=\s*"([^"]+)""#]).as_deref(), Some("https://x/a.mp4"));
    }
}
