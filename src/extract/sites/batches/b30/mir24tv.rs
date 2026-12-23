//! Mir 24 (`mir24.tv/news/<id>/<slug>`): the article's player iframe (`mir24.tv/players/...?source=<m3u8>`) carries
//! the HLS manifest in its `source` parameter. The site refuses non-browser clients (yt-dlp impersonates a browser's
//! TLS fingerprint, which dx doesn't): such a refusal answers BLOCKED.

use super::common::search;
use crate::extract::util::{html_title, html_unescape, meta, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

fn video_id(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    if !matches!(u.host_str()?, "mir24.tv" | "www.mir24.tv") {
        return None;
    }
    let p = path_parts(url);
    match p.as_slice() {
        [n, id, slug, ..] if n == "news" && !slug.is_empty() && !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()) => Some(id.clone()),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// The HLS manifest named by the page's player iframe (its last `source` parameter).
fn manifest(html: &str) -> Option<String> {
    let iframe = html_unescape(&search(html, &[r#"<iframe\b[^>]+\bsrc=["'](https?://mir24\.tv/players/[^"']+)"#])?);
    let u = url::Url::parse(&iframe).ok()?;
    let src = u.query_pairs().filter(|(k, _)| k == "source").map(|(_, v)| v.into_owned()).last()?;
    let src = if src.starts_with("//") { format!("https:{src}") } else { src };
    src.starts_with("http").then_some(src)
}

/// The firewall's refusal (its "Forbidden ... REQUEST-IP" page, or a stub of a page with no article in it; a real
/// article page is tens of kilobytes with Open Graph tags).
fn is_refusal(html: &str) -> bool {
    (html.contains("REQUEST-IP") && html.contains("Forbidden")) || (html.len() < 8000 && !html.contains("og:title") && !html.contains("<iframe"))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let html = match http.get_text(url, &[]).await {
        Ok((_, b)) => b,
        Err(e) if e.code == "HTTP_FORBIDDEN" => return Err(ExtractError::blocked("mir24.tv")),
        Err(e) => return Err(e),
    };
    if is_refusal(&html) {
        return Err(ExtractError::blocked("mir24.tv"));
    }
    let m3u8 = manifest(&html).ok_or_else(|| ExtractError::unavailable("Mir 24: no video player in this article"))?;
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: meta(&html, &["og:title"]).or_else(|| html_title(&html)).unwrap_or(id),
        extractor: "mir24.tv".into(),
        webpage_url: url.to_string(),
        thumbnail: meta(&html, &["og:image"]),
        formats: vec![Format::hls("hls", &m3u8)],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_player() {
        assert_eq!(
            video_id("https://mir24.tv/news/16635210/dni-kultury-rossii-otkrylis-v-uzbekistane.-na-prazdnichnom-koncerte-vystupili-zvezdy-rossijskoj-estrada").as_deref(),
            Some("16635210")
        );
        assert!(!matches("https://mir24.tv/news/16635210"));
        assert!(!matches("https://mir24.tv/news/list/all"));
        let html = r#"<iframe width="100%" src="https://mir24.tv/players/embed/?id=1&amp;source=https%3A%2F%2Fcdn.mir24.tv%2Fvideo%2F1%2Fplaylist.m3u8"></iframe>"#;
        assert_eq!(manifest(html).as_deref(), Some("https://cdn.mir24.tv/video/1/playlist.m3u8"));
        let rel = r#"<iframe src="https://mir24.tv/players/p?source=%2F%2Fcdn.mir24.tv%2Fa.m3u8">"#;
        assert_eq!(manifest(rel).as_deref(), Some("https://cdn.mir24.tv/a.m3u8"));
        assert!(is_refusal(r#"<h1>Forbidden</h1><p id="REQUEST-IP">IP: 1.2.3.4</p>"#));
        assert!(is_refusal("<html><script>challenge()</script></html>"));
        assert!(!is_refusal(&format!("<meta property=\"og:title\" content=\"x\">{html}")));
    }
}
