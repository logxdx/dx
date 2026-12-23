//! FILMARCHIV ON, the Austrian Film Museum's archive (`filmarchiv.at/de/filmarchiv-on/video/f_<id>`): the HLS
//! playlist on its CDN (the path is built from the id), with the page's title and description.

use super::common::cap;
use crate::extract::util::html_unescape;
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

fn media_id(url: &str) -> Option<String> {
    cap(r"^https?://(?:www\.)?filmarchiv\.at/de/filmarchiv-on/video/(f_[0-9a-zA-Z]{5,})", url, "")
}

pub fn matches(url: &str) -> bool {
    media_id(url).is_some()
}

/// `f_0305p7xKrX...` -> `f_0305/p7xKrX...`.
fn cdn_path(id: &str) -> String {
    format!("{}/{}", &id[..6], &id[6..])
}

fn text(frag: &str) -> String {
    let t = crate::extract::util::regex_cached(r"<[^>]+>").map(|r| r.replace_all(frag, " ").into_owned()).unwrap_or_default();
    html_unescape(&t.split_whitespace().collect::<Vec<_>>().join(" "))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = media_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(url, &[]).await?;
    let path = cdn_path(&id);
    let title = cap(r"(?s)<title-div[^>]*>(.*?)</title-div>", &html, "").map(|t| text(&t)).filter(|t| !t.is_empty());
    let description = cap(r#"(?s)<div[^>]+class="[^"]*\bborder-base-content\b[^"]*"[^>]*>.*?<div[^>]+class="[^"]*\bprose\b[^"]*"[^>]*>(.*?)</div>"#, &html, "")
        .map(|d| text(&d))
        .filter(|d| !d.is_empty());
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: title.unwrap_or(id),
        extractor: "FilmArchiv".into(),
        webpage_url: url.to_string(),
        description,
        thumbnail: Some(format!("https://cdn.filmarchiv.at/{path}_v1/poster.jpg")),
        formats: vec![Format::hls("hls", &format!("https://cdn.filmarchiv.at/{path}_v1_sv1/playlist.m3u8"))],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(media_id("https://www.filmarchiv.at/de/filmarchiv-on/video/f_0305p7xKrXUPBwoNE9x6mh").as_deref(), Some("f_0305p7xKrXUPBwoNE9x6mh"));
        assert!(!matches("https://www.filmarchiv.at/de/filmarchiv-on/"));
        assert_eq!(cdn_path("f_0305p7xKrXUPBwoNE9x6mh"), "f_0305/p7xKrXUPBwoNE9x6mh");
    }
}
