//! Tele13 (`t13.cl/videos/<section>/.../<slug>`): today's pages play a rudo.video player (`var videoURL =
//! 'https://rudo.video/vod/<id>'`) or embed YouTube; older pages had a JW Player setup with its sources, as yt-dlp
//! reads them.

use super::common::{cap, js_after, rudo_video};
use crate::extract::util::{meta, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

fn slug(url: &str) -> Option<String> {
    cap(r"^https?://(?:www\.)?t13\.cl/videos(?:/[^/]+)+/([\w-]+)", url, "")
}

pub fn matches(url: &str) -> bool {
    slug(url).is_some()
}

/// The old JW Player setup's sources (`jwplayer('player-vivo').setup({...})`), as formats; or the YouTube link.
fn jw_formats(html: &str) -> Option<(Vec<Format>, Option<String>, Option<String>)> {
    let setup = cap(r"(?s)jwplayer\('player-vivo'\).setup\((\{.*?\})\)", html, "")?;
    let sources = js_after(&setup, r"sources\s*:\s*")?;
    let mut formats = Vec::new();
    for s in sources.as_array().into_iter().flatten() {
        let Some(u) = s["file"].as_str().filter(|u| !u.is_empty()) else { continue };
        if u.contains("youtube.com/") || u.contains("youtu.be/") {
            return Some((vec![], None, Some(u.to_string())));
        }
        if formats.iter().any(|f: &Format| f.url == u) {
            continue;
        }
        let label = s["label"].as_str().unwrap_or("http");
        let mut f = match url_ext(u).as_deref() {
            Some("m3u8") => Format::hls("hls", u),
            Some(e) => Format::http(label, u, e),
            None => Format::http(label, u, "mp4"),
        };
        f.preference = ["Móvil", "SD", "HD"].iter().position(|q| *q == label).map(|p| p as i32);
        formats.push(f);
    }
    let title = cap(r#"title\s*:\s*"([^"]+)""#, &setup, "");
    Some((formats, title, None))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = slug(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(url, &[]).await?;
    let page_title = meta(&html, &["og:title"]).or_else(|| crate::extract::util::html_title(&html));
    if let Some((formats, title, yt)) = jw_formats(&html) {
        if let Some(yt) = yt {
            return Ok(Extracted::Url { url: yt });
        }
        if !formats.is_empty() {
            return Ok(Extracted::Video(Media {
                id: id.clone(),
                title: title.or(page_title).unwrap_or(id),
                extractor: "Tele13".into(),
                webpage_url: url.to_string(),
                thumbnail: meta(&html, &["og:image"]),
                formats,
                ..Default::default()
            }));
        }
    }
    if let Some(rudo) = cap(r#"var\s+videoURL\s*=\s*['"](https?://rudo\.video/vod/[0-9a-zA-Z]+)"#, &html, "") {
        let mut m = rudo_video(http, &rudo, url).await?;
        if m.title.is_empty() || m.title.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c.is_whitespace() || c == '-') {
            // rudo's own title is the newsroom's slug (`MEDIMOS EL MAPOCHO - 261222071`); the article's reads better.
            if let Some(t) = page_title.clone() {
                m.title = t;
            }
        }
        m.extractor = "Tele13".into();
        m.thumbnail = m.thumbnail.or_else(|| meta(&html, &["og:image"]));
        m.description = meta(&html, &["og:description"]);
        m.webpage_url = url.to_string();
        return Ok(Extracted::Video(m));
    }
    // The article's own YouTube player (not the sidebar's live channel, which has no `data-lazy` article frame).
    if let Some(yt) = cap(r#"<iframe[^>]+(?:src|data-lazy)=["'](?:https?:)?//www\.youtube(?:-nocookie)?\.com/embed/([\w-]{11})"#, &html, "") {
        return Ok(Extracted::Url { url: format!("https://www.youtube.com/watch?v={yt}") });
    }
    Err(ExtractError::unavailable("Tele13: no video on this page"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(
            slug("http://www.t13.cl/videos/actualidad/el-circulo-de-hierro-de-michelle-bachelet-en-su-regreso-a-la-moneda").as_deref(),
            Some("el-circulo-de-hierro-de-michelle-bachelet-en-su-regreso-a-la-moneda")
        );
        assert!(matches("http://www.t13.cl/videos/mundo/tendencias/video-captan-misteriosa-bola-fuego-cielos-bangkok"));
        assert!(!matches("https://www.t13.cl/videos"));
    }

    #[test]
    fn jw_setup() {
        let html = r#"<script>jwplayer('player-vivo').setup({ title: "T", sources: [{file: "https://x/a.mp4", label: "HD"}, {file: "https://x/b.m3u8", label: "SD"}] })</script>"#;
        let (f, t, yt) = jw_formats(html).unwrap();
        assert_eq!(f.len(), 2);
        assert_eq!(f[0].preference, Some(2));
        assert_eq!(t.as_deref(), Some("T"));
        assert!(yt.is_none());
    }
}
