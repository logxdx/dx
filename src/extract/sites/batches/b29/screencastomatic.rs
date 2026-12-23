//! Screencast-O-Matic, now ScreenPal (`screencast-o-matic.com/watch|player/<id>`, `screencast-o-matic.com/embed?sc=<id>`,
//! and the same links on `go.screenpal.com`, where the old ones redirect): the player page's HLS stream (set by its
//! script) or HTML5 sources, captions, title, description and duration. Password-protected videos answer
//! LOGIN_REQUIRED (dx has no video-password option).

use super::common::{clean_html, element_by_class, html5_element, re};
use crate::extract::util::{html_unescape, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use std::sync::OnceLock;

fn video_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?(?:screencast-o-matic\.com|go\.screenpal\.com)/(?:(?:watch|player)/|embed\?.*?\bsc=)([0-9a-zA-Z]+)")
        .captures(url)
        .map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// The stream the player script sets: `player.src({type: "...", src: "..."})`.
fn script_source(html: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r#"(?s)player\.src\(\s*\{[^}]*?\bsrc\s*:\s*["']([^"']+)["']"#).captures(html).map(|c| c[1].replace("\\/", "/"))
}

fn parse(html: &str, id: &str, page_url: &str, url: &str) -> Result<Media> {
    let (mut formats, subtitles, poster) = html5_element(page_url, html).unwrap_or_default();
    if let Some(src) = script_source(html) {
        if url_ext(&src).as_deref() == Some("m3u8") || src.contains(".m3u8") {
            formats.insert(0, Format::hls("hls", &src));
        } else {
            formats.insert(0, Format::http("mp4", &src, &url_ext(&src).unwrap_or_else(|| "mp4".into())));
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Screencast-O-Matic: the player has no video (removed?)"));
    }
    let title = element_by_class(html, "title-text")
        .or_else(|| element_by_class(html, "overlayTitle"))
        .map(|t| clean_html(&t))
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| id.to_string());
    let description = element_by_class(html, "summary-text")
        .or_else(|| element_by_class(html, "overlayDescription"))
        .map(|t| clean_html(&t))
        .filter(|t| !t.is_empty());
    static DUR: OnceLock<regex::Regex> = OnceLock::new();
    let duration = re(&DUR, r#"player\.duration\s*=\s*function\(\)\s*\{\s*return\s+"?(\d+(?:\.\d+)?)"?;\s*\};"#)
        .captures(html)
        .and_then(|c| c[1].parse::<f64>().ok());
    Ok(Media {
        id: id.to_string(),
        title: html_unescape(&title),
        extractor: "ScreencastOMatic".into(),
        webpage_url: url.to_string(),
        description,
        duration,
        thumbnail: poster,
        formats,
        subtitles,
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (final_url, page) = http.get_text(&format!("https://screencast-o-matic.com/player/{id}"), &[]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("Screencast-O-Matic: no such video (removed?)"),
        _ => e,
    })?;
    if page.contains("This video is private and requires a password") || crate::extract::util::html_title(&page).as_deref() == Some("Protected Content") {
        return Err(ExtractError::login("Screencast-O-Matic: this video is password-protected"));
    }
    Ok(Extracted::Video(parse(&page, &id, &final_url, url)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(video_id("http://screencast-o-matic.com/watch/c2lD3BeOPl").as_deref(), Some("c2lD3BeOPl"));
        assert_eq!(video_id("http://screencast-o-matic.com/player/c2lD3BeOPl").as_deref(), Some("c2lD3BeOPl"));
        assert_eq!(video_id("http://screencast-o-matic.com/embed?ff=true&sc=cbV2r4Q5TL&fromPH=true&a=1").as_deref(), Some("cbV2r4Q5TL"));
        assert_eq!(video_id("https://go.screenpal.com/watch/c3lr06VvdqS").as_deref(), Some("c3lr06VvdqS"));
        assert!(video_id("https://go.screenpal.com/pricing").is_none());
    }

    #[test]
    fn page() {
        let h = r#"<script>player.duration = function() {
                        return "130.01";
                    };
 player.src({
                            type: "application/x-mpegURL",
                            src: "https://hls.screencast-o-matic.com/x/c3/hls.m3u8?w=3840&i=c3"
                        });</script>
<h1 id="overlay-title" class="overlayTitle"><div class="title-text"> Screencast-O-Matic: The Fast </div></h1>
<div class="overlayDescription"><div class="summary-text"> An overview. </div></div>
<video id="mp4Player" poster="https://d/preview.jpg"><track kind="captions" src="https://go.screenpal.com/captions/a/c3/1/0" srclang="en" label="English" /></video>"#;
        let m = parse(h, "c3", "https://go.screenpal.com/player/c3", "https://u").unwrap();
        assert_eq!(m.title, "Screencast-O-Matic: The Fast");
        assert_eq!(m.description.as_deref(), Some("An overview."));
        assert_eq!(m.duration, Some(130.01));
        assert_eq!(m.formats[0].url, "https://hls.screencast-o-matic.com/x/c3/hls.m3u8?w=3840&i=c3");
        assert_eq!(m.subtitles["en"][0].ext, "vtt");
        assert_eq!(m.thumbnail.as_deref(), Some("https://d/preview.jpg"));
    }
}
