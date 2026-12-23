//! peer.tv (yt-dlp's PeerTV, `peer.tv`): `peer.tv/<de|it|en>/<id>`. The page loads the player script
//! `player.peer.tv/js/<key>/`, which hands out a session id; the player frame `player.peer.tv/jsc/<key>/<session>`
//! then names the HLS `playlist_url`.
//!
//! The player now also sends a nonce its script computes from a server value before the frame is served, a
//! client check yt-dlp's port predates; dx doesn't compute it, so a refused frame answers BLOCKED.

use super::common::{js_to_json, meta_any, rx, search};
use crate::extract::util::html_unescape;
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

fn video_id(url: &str) -> Option<String> {
    rx(r"^https?://(?:www\.)?peer\.tv/(?:de|it|en)/(\d+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn video_key(html: &str) -> Option<String> {
    search(html, &[r"player\.peer\.tv/js/([a-zA-Z0-9]+)"])
}

fn session_id(js: &str) -> Option<String> {
    search(js, &[r#"["']session_id["']:\s*["']([a-zA-Z0-9]+)["']"#])
}

fn playlist_url(player: &str) -> Option<String> {
    let lit = search(player, &[r#"["']playlist_url["']:\s*(["'][^"']+["'])"#])?;
    serde_json::from_str::<String>(&js_to_json(&lit)).ok().map(|s| s.replace("\\/", "/"))
}

fn page_title(html: &str) -> Option<String> {
    search(html, &[r"(?s)<h1>(.+?)</h1>"]).map(|t| super::common::clean_html(&t).replace('\u{a0}', " ").split_whitespace().collect::<Vec<_>>().join(" "))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(url, &[]).await?;
    let key = video_key(&html).ok_or_else(|| ExtractError::parse("peer.tv: no player on the page"))?;
    let (_, js) = http.get_text(&format!("https://player.peer.tv/js/{key}/"), &[("Referer", "https://www.peer.tv/")]).await?;
    let session = session_id(&js).ok_or_else(|| ExtractError::parse("peer.tv: no player session"))?;
    let frame = format!(
        "https://player.peer.tv/jsc/{key}/{session}?jsr=aHR0cHM6Ly93d3cucGVlci50di9kZS84NDE=&cs=UTF-8&mq=2&ua=0&webm=p&mp4=p&hls=1"
    );
    let player = match http.get_text(&frame, &[("Referer", "https://www.peer.tv/")]).await {
        Ok((_, b)) => b,
        Err(e) if matches!(e.code, "HTTP_FORBIDDEN" | "HTTP_STATUS") => {
            return Err(ExtractError::new(
                "BLOCKED",
                "peer.tv: the player refused the request (it wants a nonce its script computes, a client check dx doesn't run)",
            ))
        }
        Err(e) => return Err(e),
    };
    let m3u8 = playlist_url(&player).ok_or_else(|| ExtractError::parse("peer.tv: no playlist in the player"))?;
    Ok(Extracted::Video(Media {
        title: page_title(&html).map(|t| html_unescape(&t)).unwrap_or_else(|| id.clone()),
        id,
        extractor: "peer.tv".into(),
        webpage_url: url.into(),
        description: meta_any(&html, &["og:description", "description"]),
        thumbnail: meta_any(&html, &["og:image", "image"]),
        formats: vec![Format::hls("hls", &m3u8)],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_player() {
        assert_eq!(video_id("https://www.peer.tv/de/841").as_deref(), Some("841"));
        assert!(!matches("https://www.peer.tv/de/video/die-brunnenburg"));
        assert_eq!(video_key(r#"<script src="https://player.peer.tv/js/24eecbdedd42e93134f3191844213973/"></script>"#).as_deref(), Some("24eecbdedd42e93134f3191844213973"));
        assert_eq!(session_id(r#"{"global":{"session_id":"8d909547bad7c87b2cd03e6e0e816778"}}"#).as_deref(), Some("8d909547bad7c87b2cd03e6e0e816778"));
        assert_eq!(playlist_url(r#"var c = {'playlist_url': 'https:\/\/cdn.peer.tv\/x\/playlist.m3u8'};"#).as_deref(), Some("https://cdn.peer.tv/x/playlist.m3u8"));
        assert_eq!(page_title("<h1> <small>Schlossgeschichten:</small> Die&nbsp;Brunnenburg </h1>").as_deref(), Some("Schlossgeschichten: Die Brunnenburg"));
    }
}
