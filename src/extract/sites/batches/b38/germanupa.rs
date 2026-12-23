//! German UPA media library (yt-dlp's Germanupa, `germanupa.de/mediathek/<slug>`): the page embeds its video through
//! an oEmbed proxy iframe (`germanupa.de/media/oembed?url=<vimeo link>`), handed to dx's Vimeo player with the page as
//! Referer. These videos are embed-only: Vimeo's API and `/config` refuse them, so the player page, loaded with the
//! German UPA page as Referer, is read here first (its inline `window.playerConfig` holds the HLS and DASH links);
//! podcast pages embed a SoundCloud player instead (yt-dlp's generic fallback), handed to SoundCloud.
//! Members-only pages answer LOGIN_REQUIRED.

use super::common::{get_status, page, re};
use crate::extract::util::{html_unescape, jnum, jstr, query_param, smuggle_referer, unsmuggle_referer};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;
use std::sync::OnceLock;

/// The inline `window.playerConfig` of a Vimeo player page.
fn player_config(html: &str) -> Option<Value> {
    let at = html.find("window.playerConfig")?;
    let rest = &html[at..];
    let start = rest.find('{')?;
    let mut stream = serde_json::Deserializer::from_str(&rest[start..]).into_iter::<Value>();
    stream.next()?.ok()
}

/// A Vimeo video from its player config: the default CDN's HLS and DASH manifests.
fn vimeo_media(cfg: &Value, page_url: &str) -> Option<Media> {
    let files = &cfg["request"]["files"];
    let mut formats = Vec::new();
    for kind in ["hls", "dash"] {
        let cdns = &files[kind]["cdns"];
        let url = jstr(&files[kind], &["default_cdn"])
            .and_then(|d| jstr(cdns, &[&d, "url"]))
            .or_else(|| cdns.as_object()?.values().find_map(|c| jstr(c, &["url"])))
            // Vimeo's "dash" entry is usually its own JSON segment index, not an MPD: only a real MPD is kept.
            .filter(|u| u.starts_with("http") && (kind == "hls" || u.contains(".mpd")));
        if let Some(u) = url {
            let f = if kind == "hls" { Format::hls("hls", &u) } else { Format::dash("dash", &u) };
            formats.push(f.header("Referer", "https://player.vimeo.com/"));
        }
    }
    if formats.is_empty() {
        return None;
    }
    let v = &cfg["video"];
    Some(Media {
        id: jstr(v, &["id"])?,
        title: jstr(v, &["title"]).unwrap_or_default(),
        extractor: "vimeo".into(),
        webpage_url: page_url.to_string(),
        uploader: jstr(v, &["owner", "name"]),
        uploader_id: jstr(v, &["owner", "url"]).and_then(|u| u.trim_end_matches('/').rsplit('/').next().map(str::to_string)),
        duration: jnum(v, &["duration"]),
        thumbnail: jstr(v, &["thumbnail_url"]).or_else(|| jstr(v, &["thumbs", "base"])),
        formats,
        ..Default::default()
    })
}

const SITE: &str = "German UPA";

fn slug(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    Some(re(&RE, r"^https?://germanupa\.de/mediathek/([\w-]+)").captures(url)?[1].to_string())
}

pub fn matches(url: &str) -> bool {
    slug(url).is_some()
}

/// Where the page's media lives: the Vimeo player (with the page as Referer) or another embed's link.
fn embed(html: &str, page_url: &str) -> Option<String> {
    static OEMBED: OnceLock<regex::Regex> = OnceLock::new();
    static FRAME: OnceLock<regex::Regex> = OnceLock::new();
    if let Some(c) = re(&OEMBED, r#"<iframe[^>]+data-src\s*=\s*["'](https://germanupa\.de/media/oembed\?url=[^"']+)["']"#).captures(html) {
        if let Some(inner) = query_param(&html_unescape(&c[1]), "url").filter(|u| u.starts_with("http")) {
            if let Some(rest) = inner.strip_prefix("https://vimeo.com/") {
                let id: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
                if !id.is_empty() {
                    return Some(smuggle_referer(&format!("https://player.vimeo.com/video/{id}"), page_url));
                }
            }
            return Some(inner);
        }
    }
    // The generic fallback: a player iframe that is loaded once cookies are accepted (`data-src`).
    re(&FRAME, r#"<iframe[^>]+(?:data-)?src\s*=\s*["'](https://(?:w\.soundcloud\.com/player/|player\.vimeo\.com/video/|www\.youtube(?:-nocookie)?\.com/embed/)[^"']+)["']"#)
        .captures(html)
        .map(|c| html_unescape(&c[1]))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    slug(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = page(http, url, SITE).await?;
    if let Some(next) = embed(&html, url) {
        let (player, referer) = unsmuggle_referer(&next);
        if let (true, Some(r)) = (player.starts_with("https://player.vimeo.com/video/"), referer) {
            if let Ok((200, _, p)) = get_status(http, &player, &[("Referer", &r)]).await {
                if let Some(m) = player_config(&p).and_then(|c| vimeo_media(&c, url)) {
                    return Ok(Extracted::Video(m));
                }
            }
        }
        return Ok(Extracted::Url { url: next });
    }
    static LOGIN: OnceLock<regex::Regex> = OnceLock::new();
    if re(&LOGIN, r#"<div[^>]+class\s*=\s*["'][^"']*login-wrapper"#).is_match(&html) {
        return Err(ExtractError::login(format!("{SITE}: this video is only available for members (pass --cookies)")));
    }
    Err(ExtractError::unavailable(format!("{SITE}: no video or audio on this page")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_embeds() {
        assert_eq!(slug("https://germanupa.de/mediathek/4-figma-beratung-deine-sprechstunde-fuer-figma-fragen").as_deref(), Some("4-figma-beratung-deine-sprechstunde-fuer-figma-fragen"));
        assert!(!matches("https://germanupa.de/events"));
        let page = "https://germanupa.de/mediathek/x";
        let v = embed(r#"<iframe data-cookiefirst-category="functional" data-src="https://germanupa.de/media/oembed?url=https%3A//vimeo.com/909179246%3Fshare%3Dcopy&amp;max_width=0&amp;hash=a" frameborder="0">"#, page).unwrap();
        assert_eq!(crate::extract::util::unsmuggle_referer(&v), ("https://player.vimeo.com/video/909179246".to_string(), Some(page.to_string())));
        let s = embed(r#"<iframe width="100%" data-src="https://w.soundcloud.com/player/?url=https%3A//api.soundcloud.com/tracks/1867346676&amp;visual=" title="t">"#, page).unwrap();
        assert_eq!(s, "https://w.soundcloud.com/player/?url=https%3A//api.soundcloud.com/tracks/1867346676&visual=");
        assert_eq!(embed("<div class=\"login-wrapper\"></div>", page), None);
        let player = r#"<script>window.playerConfig = {"request":{"files":{"dash":{"cdns":{"a":{"url":"https://v/d.mpd"}},"default_cdn":"a"},
            "hls":{"cdns":{"a":{"url":"https://v/h.m3u8"},"b":{"url":"https://w/h.m3u8"}},"default_cdn":"b"}}},
            "video":{"id":909179246,"title":"Tutorial: #4","duration":3987,"owner":{"name":"German UPA","url":"https://vimeo.com/germanupa"}}}; var x = 1;</script>"#;
        let m = vimeo_media(&player_config(player).unwrap(), page).unwrap();
        assert_eq!((m.id.as_str(), m.title.as_str(), m.duration), ("909179246", "Tutorial: #4", Some(3987.0)));
        assert_eq!(m.formats.iter().map(|f| f.url.as_str()).collect::<Vec<_>>(), ["https://w/h.m3u8", "https://v/d.mpd"]);
        assert_eq!(m.uploader_id.as_deref(), Some("germanupa"));
    }
}
