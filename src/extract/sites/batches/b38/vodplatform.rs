//! VOD Platform / KwikMotion embeds (yt-dlp's VODPlatform): `vod-platform.net/embed/<key>`,
//! `embed.kwikmotion.com/embed/<key>`. The embed page's hidden form fields hold the Wowza HLS (or DASH) link and
//! the thumbnail; Wowza serves the same stream as HLS and DASH. A removed video redirects to the platform's
//! "Video Not Available" placeholder, answered VIDEO_UNAVAILABLE.

use super::common::{hidden_inputs, page, re};
use crate::extract::util::{html_unescape, meta};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use std::sync::OnceLock;

const SITE: &str = "VOD Platform";

fn video_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    Some(re(&RE, r"^https?://(?:(?:www\.)?vod-platform\.net|embed\.kwikmotion\.com)/[eE]mbed/([^/?#]+)").captures(url)?[1].to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// The Wowza stream as HLS and DASH (yt-dlp's `_extract_wowza_formats` without the f4m/SMIL/RTMP variants).
fn wowza_formats(link: &str) -> Vec<Format> {
    static TAIL: OnceLock<regex::Regex> = OnceLock::new();
    let base = re(&TAIL, r"/(?:playlist\.m3u8|manifest\.mpd|manifest\.f4m|jwplayer\.smil)(\?.*)?$").replace(link, "");
    let query = link.split_once('?').map(|(_, q)| format!("?{q}")).unwrap_or_default();
    if base == link {
        // Not a Wowza layout: the link as it is.
        return vec![if link.contains(".mpd") { Format::dash("dash", link) } else { Format::hls("hls", link) }];
    }
    vec![Format::hls("hls", &format!("{base}/playlist.m3u8{query}")), Format::dash("dash", &format!("{base}/manifest.mpd{query}"))]
}

fn parse(id: &str, url: &str, html: &str) -> Result<Media> {
    let title = meta(html, &["og:title"]).map(|t| html_unescape(&t));
    let inputs = hidden_inputs(html);
    if title.as_deref() == Some("Video Not Available") || inputs.get("HiddenMyKey").is_some_and(|k| k != id) {
        return Err(ExtractError::unavailable(format!("{SITE}: video not available")));
    }
    let link = inputs
        .get("HiddenmyhHlsLink")
        .or(inputs.get("HiddenmyDashLink"))
        .filter(|l| !l.is_empty())
        .ok_or_else(|| ExtractError::unavailable(format!("{SITE}: no stream on this embed")))?;
    let link = if link.starts_with("//") { format!("https:{link}") } else { link.clone() };
    Ok(Media {
        id: id.to_string(),
        title: title.unwrap_or_else(|| id.to_string()),
        extractor: "VODPlatform".into(),
        webpage_url: url.to_string(),
        thumbnail: inputs.get("HiddenThumbnail").filter(|t| !t.is_empty()).cloned().or_else(|| meta(html, &["og:image"])),
        formats: wowza_formats(&link),
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = page(http, url, SITE).await?;
    Ok(Extracted::Video(parse(&id, url, &html)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_embed() {
        assert_eq!(video_id("http://vod-platform.net/embed/RufMcytHDolTH1MuKHY9Fw").as_deref(), Some("RufMcytHDolTH1MuKHY9Fw"));
        assert_eq!(video_id("http://embed.kwikmotion.com/embed/RufMcytHDolTH1MuKHY9Fw").as_deref(), Some("RufMcytHDolTH1MuKHY9Fw"));
        assert_eq!(video_id("https://www.vod-platform.net/Embed/abc?x=1").as_deref(), Some("abc"));
        let html = r#"<meta property="og:title" content="LBCi News_ النصرة" /><input name="HiddenMyKey" type="hidden" value="K1" />
<input name="HiddenmyhHlsLink" type="hidden" value="https://w.kwikmotion.com/vod/_definst_/mp4:a/b.mp4/playlist.m3u8?t=1" /><input name="HiddenThumbnail" type="hidden" value="https://t/x.jpg" />"#;
        let m = parse("K1", "u", html).unwrap();
        assert_eq!(m.title, "LBCi News_ النصرة");
        assert_eq!(m.formats.len(), 2);
        assert_eq!(m.formats[1].url, "https://w.kwikmotion.com/vod/_definst_/mp4:a/b.mp4/manifest.mpd?t=1");
        assert_eq!(m.thumbnail.as_deref(), Some("https://t/x.jpg"));
        let gone = r#"<meta property="og:title" content="Video Not Available" /><input name="HiddenMyKey" type="hidden" value="other" />"#;
        assert_eq!(parse("K1", "u", gone).unwrap_err().code, "VIDEO_UNAVAILABLE");
    }
}
