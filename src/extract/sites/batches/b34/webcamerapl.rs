//! webcamera.pl live cameras (`<camera>.webcamera.pl`): the page's player carries the camera's live HLS link in ROT13.

use super::common::{media, rot13, rx, search};
use crate::extract::util::{html_unescape, meta};
use crate::extract::{ExtractError, Extracted, Format, Http, Result};

fn cam_id(url: &str) -> Option<String> {
    let c = rx(r"^https?://([\w-]+)\.webcamera\.pl(?:[/?#:]|$)").captures(url)?;
    let id = c[1].to_string();
    (id != "www").then_some(id)
}

pub fn matches(url: &str) -> bool {
    cam_id(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = cam_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http.get_text(url, &[]).await?;
    let hidden = search(&page, &[r#"data-src\s*=\s*"(uggc[^"]+\.z3h8)""#])
        .ok_or_else(|| ExtractError::unavailable("webcamera.pl: no video/audio found at this link"))?;
    let m3u8 = rot13(&hidden);
    let title = search(&page, &[r"<h1\b[^>]*>([^>]+)</h1>"])
        .map(|t| html_unescape(t.trim()))
        .or_else(|| meta(&page, &["og:title"]))
        .unwrap_or_else(|| id.clone());
    let mut m = media("Webcamerapl", &id, &title, url);
    m.formats = vec![Format::hls("hls", &m3u8)];
    m.is_live = Some(true);
    m.thumbnail = search(&page, &[r#"<video[^>]+poster="([^"]+)""#]);
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(cam_id("https://warszawa-plac-zamkowy.webcamera.pl").as_deref(), Some("warszawa-plac-zamkowy"));
        assert_eq!(cam_id("https://gdansk-stare-miasto.webcamera.pl/").as_deref(), Some("gdansk-stare-miasto"));
        assert!(cam_id("https://www.webcamera.pl/").is_none());
        assert!(cam_id("https://webcamera.pl/").is_none());
        assert!(cam_id("https://a.webcamera.pl.evil.com/").is_none());
        assert_eq!(rot13("uggcf://ubxgnfgernz2.jropnzren.cy/k/cynlyvfg.z3h8"), "https://hoktastream2.webcamera.pl/x/playlist.m3u8");
    }
}
