//! Glide video messages (yt-dlp's Glide): `share.glide.me/<id>`. The share page carries the clip as a `<source>`
//! (or `og:video`) and its poster as `<img id="video-thumbnail">` (or `og:image`).

use super::common::{meta_any, rx, search};
use crate::extract::util::{html_title, html_unescape, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

fn clip_id(url: &str) -> Option<String> {
    rx(r"^https?://share\.glide\.me/([A-Za-z0-9\-=_+]+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    clip_id(url).is_some()
}

fn proto_relative(u: String) -> String {
    if u.starts_with("//") {
        format!("https:{u}")
    } else {
        u
    }
}

/// (video link, thumbnail, title) of a share page.
fn parse(html: &str) -> (Option<String>, Option<String>, Option<String>) {
    let video = search(html, &[r#"<source[^>]+src=["']([^"']+)["']"#])
        .map(|s| proto_relative(html_unescape(&s)))
        .or_else(|| meta_any(html, &["og:video:secure_url", "og:video", "og:video:url"]));
    let thumb = search(html, &[r#"<img[^>]+id=["']video-thumbnail["'][^>]+src=["']([^"']+)["']"#])
        .map(|s| proto_relative(html_unescape(&s)))
        .or_else(|| meta_any(html, &["og:image"]));
    let title = meta_any(html, &["og:title"]).or_else(|| html_title(html));
    (video, thumb, title)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = clip_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(url, &[]).await.map_err(|e| {
        if e.code == "NOT_FOUND" {
            ExtractError::new("NOT_FOUND", "Glide: video not found (the share link has expired or the service is gone)")
        } else {
            e
        }
    })?;
    let (video, thumb, title) = parse(&html);
    let video = video.filter(|v| v.starts_with("http")).ok_or_else(|| ExtractError::unavailable("Glide: no video on the share page"))?;
    let ext = url_ext(&video).filter(|e| e.len() <= 4).unwrap_or_else(|| "mp4".into());
    Ok(Extracted::Video(Media {
        title: title.unwrap_or_else(|| id.clone()),
        id,
        extractor: "Glide".into(),
        webpage_url: url.into(),
        thumbnail: thumb.filter(|t| t.starts_with("http")),
        formats: vec![Format::http(&ext, &video, &ext)],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_page() {
        assert_eq!(clip_id("http://share.glide.me/UZF8zlmuQbe4mr+7dCiQ0w==").as_deref(), Some("UZF8zlmuQbe4mr+7dCiQ0w=="));
        assert!(!matches("http://www.glide.me/"));
        let h = r#"<meta property="og:title" content="Damon&#39;s Glide message"><video><source src="//d1.cloudfront.net/v.mp4" type="video/mp4"></video><img class="x" id="video-thumbnail" src="//d2.cloudfront.net/t.jpg">"#;
        let (v, t, ti) = parse(h);
        assert_eq!(v.as_deref(), Some("https://d1.cloudfront.net/v.mp4"));
        assert_eq!(t.as_deref(), Some("https://d2.cloudfront.net/t.jpg"));
        assert_eq!(ti.as_deref(), Some("Damon's Glide message"));
    }
}
