//! rudo.video, the player of Chilean news and radio sites (`rudo.video/vod/<id>`, `/podcast/<id>`, `/live/<channel>`):
//! the player page's stream link (`var streamURL`, else its `<source>`), with the auth token some players fetch from a
//! token endpoint listed in a script array; a player that only wraps a YouTube video hands over to YouTube.

use super::common::{cap, js_after};
use crate::extract::util::{abs_url, enc, html_unescape, meta, unsmuggle_referer, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

/// (kind, id).
fn parts(url: &str) -> Option<(String, String)> {
    let c = crate::extract::util::regex_cached(r"^https?://rudo\.video/(vod|podcast|live)/([^/?&#]+)").ok()?.captures(url)?;
    Some((c[1].to_string(), c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    parts(&unsmuggle_referer(url).0).is_some()
}

fn grab(html: &str, re: &str) -> Option<String> {
    cap(re, html, "").map(|s| html_unescape(s.trim())).filter(|s| !s.is_empty())
}

/// The stream link of a player page: `var streamURL = '...'` (its query dropped), else the `<source>` link.
fn stream_url(page: &str) -> Option<String> {
    grab(page, r#"var\s+streamURL\s*=\s*['"]([^?'"]+)"#).or_else(|| grab(page, r#"<source[^>]+src=['"]([^'"]+)"#)).map(|s| abs_url(&s))
}

fn title(page: &str) -> Option<String> {
    grab(page, r#"var\s+titleVideo\s*=\s*'((?:[^'\\]|\\.)+)'"#)
        .or_else(|| grab(page, r#"var\s+titleVideo\s*=\s*"((?:[^"\\]|\\.)+)""#))
        .map(|t| t.replace("\\'", "'").replace("\\\"", "\""))
        .or_else(|| meta(page, &["og:title", "twitter:title"]))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (link, referer) = unsmuggle_referer(url);
    let (kind, id) = parts(&link).ok_or_else(|| ExtractError::unsupported(url))?;
    let is_live = kind == "live";
    let headers: Vec<(&str, &str)> = referer.as_deref().map(|r| vec![("Referer", r)]).unwrap_or_default();
    let (_, page) = http.get_text(&link, &headers).await?;
    if page.contains("Streaming is not available in your area") {
        return Err(ExtractError::new("GEO_BLOCKED", "rudo.video: this stream is not available in your country"));
    }
    // A removed video answers 200 with the player's own 404 page.
    if page.contains("<title>RUDO OVP | 404</title>") {
        return Err(ExtractError::unavailable("rudo.video: this video no longer exists"));
    }
    let Some(mut src) = stream_url(&page) else {
        if let Some(yt) = grab(&page, r#"file:\s*['"]((?:https?:)//(?:www\.)?youtube\.com[^'"]+)"#) {
            return Ok(Extracted::Url { url: yt });
        }
        return Err(ExtractError::unavailable("rudo.video: no stream link on the player page"));
    };
    // Some players list a token endpoint in a script array; its auth token is added to the stream link.
    if let Some(arr) = js_after(&page, r"<script>var\s+_\$_[a-zA-Z0-9]+\s*=") {
        let token_url = arr.as_array().into_iter().flatten().filter_map(|v| v.as_str()).find(|s| s.starts_with("http"));
        let token_url = token_url.ok_or_else(|| ExtractError::parse("rudo.video: invalid access token array"))?;
        let t = http.get_json(token_url, &[("Referer", &link)]).await?;
        let tok = t["data"]["authToken"].as_str().ok_or_else(|| ExtractError::parse("rudo.video: no auth token"))?;
        src = format!("{src}{}auth-token={}", if src.contains('?') { '&' } else { '?' }, enc(tok));
    }
    let f = match url_ext(&src).as_deref() {
        Some("m3u8") => Format::hls("hls", &src),
        Some("mp3") => Format::http("mp3", &src, "mp3").audio_only("mp3"),
        Some(e) => Format::http("http", &src, e),
        None => Format::http("http", &src, "mp4"),
    };
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: title(&page).unwrap_or(id),
        extractor: "RudoVideo".into(),
        webpage_url: link.clone(),
        uploader: grab(&page, r#"var\s+videoAuthor\s*=\s*['"]([^?'"]+)"#),
        thumbnail: grab(&page, r#"var\s+posterIMG\s*=\s*['"]([^?'"]+)"#).map(|t| abs_url(&t)).or_else(|| meta(&page, &["og:image"])),
        is_live: Some(is_live),
        formats: vec![f.header("Referer", "https://rudo.video/")],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(parts("https://rudo.video/podcast/cz2wrUy8l0o"), Some(("podcast".into(), "cz2wrUy8l0o".into())));
        assert_eq!(parts("https://rudo.video/vod/bN5AaJ"), Some(("vod".into(), "bN5AaJ".into())));
        assert_eq!(parts("https://rudo.video/live/t13-13cl"), Some(("live".into(), "t13-13cl".into())));
        assert!(!matches("https://rudo.video/embed/abc"));
    }

    #[test]
    fn page() {
        let p = r#"<script>var streamURL = 'https://x.rudo.video/a/playlist.m3u8?x=1'; var titleVideo = 'It\'s here'; var videoAuthor = "La Tercera";</script>"#;
        assert_eq!(stream_url(p).as_deref(), Some("https://x.rudo.video/a/playlist.m3u8"));
        assert_eq!(title(p).as_deref(), Some("It's here"));
        assert_eq!(stream_url(r#"<video><source src="//cdn.rudo.video/a.mp3"></video>"#).as_deref(), Some("https://cdn.rudo.video/a.mp3"));
    }
}
