//! APA's video player (Austria Presse Agentur, used by vol.at, Kleine Zeitung and others):
//! `<sub>.apa.at/embed/<uuid>`. The player page names an HLS ladder and a progressive MP4, or a JW Player media id.

use super::common::search;
use crate::extract::util::html_unescape;
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

/// (base `https://<sub>.apa.at`, uuid).
fn parse(url: &str) -> Option<(String, String)> {
    let re = crate::extract::util::regex_cached(r"^(https?://[^/]+\.apa\.at)/embed/([\da-f]{8}-[\da-f]{4}-[\da-f]{4}-[\da-f]{4}-[\da-f]{12})").ok()?;
    let c = re.captures(url)?;
    Some((c[1].to_string(), c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    parse(url).is_some()
}

/// A `"field": "value"` (or single-quoted) setting of the player config; None when missing or empty.
fn field(page: &str, name: &str) -> Option<String> {
    search(page, &[&format!(r#"\b{name}["']\s*:\s*"([^"]+)""#), &format!(r#"\b{name}["']\s*:\s*'([^']+)'"#)]).map(|s| html_unescape(&s))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (base, id) = parse(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http.get_text(&format!("{base}/player/{id}"), &[]).await?;
    if let Some(jw) = search(&page, &[r#"media[iI]d\s*:\s*["']([a-zA-Z0-9]{8})"#]) {
        return Ok(Extracted::Url { url: format!("https://cdn.jwplayer.com/players/{jw}.html") });
    }
    let mut formats = Vec::new();
    for fid in ["hls", "progressive"] {
        let Some(u) = field(&page, fid).filter(|u| u.starts_with("http")) else { continue };
        if u.contains(".m3u8") {
            formats.push(Format::hls("hls", &u));
        } else {
            let mut f = Format::http(fid, &u, "mp4");
            f.height = search(&u, &[r"(\d+)\.mp4"]).and_then(|h| h.parse().ok());
            formats.push(f);
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("APA: no video in this player"));
    }
    Ok(Extracted::Video(Media {
        title: field(&page, "title").unwrap_or_else(|| id.clone()),
        id,
        extractor: "APA".into(),
        webpage_url: url.into(),
        description: field(&page, "description"),
        thumbnail: field(&page, "poster"),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_fields() {
        assert_eq!(
            parse("http://uvp.apa.at/embed/293f6d17-692a-44e3-9fd5-7b178f3a1029"),
            Some(("http://uvp.apa.at".into(), "293f6d17-692a-44e3-9fd5-7b178f3a1029".into()))
        );
        assert!(matches("https://uvp-apapublisher.sf.apa.at/embed/2f94e9e6-d945-4db2-9548-f9a41ebf7b78"));
        assert!(matches("http://uvp-kleinezeitung.sf.apa.at/embed/f1c44979-dba2-4ebf-b021-e4cf2cac3c81"));
        assert!(!matches("https://www.apa.at/embed/xyz"));
        let page = r#"{"title": "", "hls": "https://a/x.m3u8", 'poster': 'https://a/p.jpg'}"#;
        assert_eq!(field(page, "title"), None);
        assert_eq!(field(page, "hls").as_deref(), Some("https://a/x.m3u8"));
        assert_eq!(field(page, "poster").as_deref(), Some("https://a/p.jpg"));
    }
}
