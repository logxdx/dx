//! BioBioChile TV articles (`biobiochile.cl/noticias/.../<slug>.shtml`, `tv.biobiochile.cl/notas/...`): the article
//! embeds a rudo.video player, whose page gives the stream (`var streamURL`), title and author.

use crate::extract::util::{abs_url, html_unescape, meta, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn video_id(url: &str) -> Option<String> {
    let re = crate::extract::util::regex_cached(r"^https?://(?:tv|www)\.biobiochile\.cl/(?:notas|noticias)/(?:[^/]+/)+([^/?#]+)\.shtml").ok()?;
    re.captures(url).map(|c| c[1].to_string())
}

fn grab(html: &str, re: &str) -> Option<String> {
    crate::extract::util::regex_cached(re).ok()?.captures(html).map(|c| html_unescape(c[1].trim())).filter(|s| !s.is_empty())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(url, &[]).await?;
    // Newer players add a skin path after the id (`/vod/<id>/skin/simple/o/...`); the player page is the bare link.
    let rudo = grab(&html, r#"<iframe[^>]+src=["']((?:https?:)?//rudo\.video/vod/[0-9a-zA-Z]+)(?:/[^"']*)?["']"#)
        .ok_or_else(|| ExtractError::unavailable("BioBioChile: no video on this page"))?;
    let rudo = abs_url(&rudo);
    let uploader = grab(&html, r#"<a[^>]+href=["'](?:https?://(?:busca|www)\.biobiochile\.cl)?/(?:lista/)?(?:author|autor)[^>]+>(.+?)</a>"#);
    let page_title = meta(&html, &["og:title"]).map(|t| t.trim_end_matches(" - BioBioChile TV").to_string());
    let mut m = rudo_video(http, &rudo, url).await?;
    // As yt-dlp's url_transparent result: the player's own title wins, the article fills the gaps.
    if m.title.is_empty() {
        m.title = page_title.unwrap_or_else(|| id.clone());
    }
    m.thumbnail = m.thumbnail.or_else(|| meta(&html, &["og:image"]));
    m.uploader = m.uploader.or(uploader);
    m.webpage_url = url.to_string();
    Ok(Extracted::Video(m))
}

/// A `rudo.video/vod/<id>` player page (yt-dlp's RudoVideo, the VOD case).
async fn rudo_video(http: &Http, rudo: &str, referer: &str) -> Result<Media> {
    let rid = rudo.rsplit('/').next().unwrap_or_default().to_string();
    let (_, page) = http.get_text(rudo, &[("Referer", referer)]).await?;
    if page.contains("Streaming is not available in your area") {
        return Err(ExtractError::new("GEO_BLOCKED", "rudo.video: this video is not available in your country"));
    }
    let src = grab(&page, r#"var\s+streamURL\s*=\s*['"]([^?'"]+)"#)
        .or_else(|| grab(&page, r#"<source[^>]+src=['"]([^'"]+)"#))
        .ok_or_else(|| ExtractError::unavailable("rudo.video: no stream link"))?;
    let mut src = abs_url(&src);
    // Some players list a token endpoint in a script array; its auth token is added to the stream link.
    if let Some(arr) = super::common::js_after(&page, r"<script>var\s+_\$_[a-zA-Z0-9]+\s*=") {
        let token_url = arr.as_array().into_iter().flatten().filter_map(|v| v.as_str()).find(|s| s.starts_with("http"));
        let token_url = token_url.ok_or_else(|| ExtractError::parse("rudo.video: invalid access token array"))?;
        let t = http.get_json(token_url, &[("Referer", rudo)]).await?;
        if let Some(tok) = t["data"]["authToken"].as_str() {
            src = format!("{src}{}auth-token={}", if src.contains('?') { '&' } else { '?' }, crate::extract::util::enc(tok));
        }
    }
    let f = match url_ext(&src).as_deref() {
        Some("m3u8") => Format::hls("hls", &src),
        Some("mp3") => Format::http("mp3", &src, "mp3").audio_only("mp3"),
        Some(e) => Format::http("http", &src, e),
        None => Format::http("http", &src, "mp4"),
    };
    Ok(Media {
        id: rid,
        // The title may hold escaped quotes (`'L\'Oréal ...'`).
        title: grab(&page, r#"var\s+titleVideo\s*=\s*'((?:[^'\\]|\\.)+)'"#)
            .or_else(|| grab(&page, r#"var\s+titleVideo\s*=\s*"((?:[^"\\]|\\.)+)""#))
            .map(|t| t.replace("\\'", "'").replace("\\\"", "\""))
            .or_else(|| meta(&page, &["og:title"]))
            .unwrap_or_default(),
        extractor: "BioBioChileTV".into(),
        uploader: grab(&page, r#"var\s+videoAuthor\s*=\s*['"]([^?'"]+)"#),
        thumbnail: grab(&page, r#"var\s+posterIMG\s*=\s*['"]([^?'"]+)"#).map(|t| abs_url(&t)),
        formats: vec![f.header("Referer", "https://rudo.video/")],
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids() {
        assert_eq!(
            video_id("http://tv.biobiochile.cl/notas/2015/10/21/sobre-camaras-y-camarillas-parlamentarias.shtml").as_deref(),
            Some("sobre-camaras-y-camarillas-parlamentarias")
        );
        assert_eq!(
            video_id("http://www.biobiochile.cl/noticias/bbtv/comentarios-bio-bio/2016/07/08/edecanes-del-congreso.shtml").as_deref(),
            Some("edecanes-del-congreso")
        );
        assert!(video_id("https://www.biobiochile.cl/portada/bbtv/index.html").is_none());
    }
}
