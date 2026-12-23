//! Popcorntimes (`popcorntimes.tv/<lang>/m/<id>/<slug>`): free films. The page hides the MP4 link in `PCTMLOC`,
//! ROT13 of its base64; the link is `null` where the film isn't offered (outside Germany).

use super::common::{clean_html, re, search};
use crate::extract::util::{html_unescape, meta};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use std::sync::OnceLock;

fn ids(url: &str) -> Option<(String, String)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"^https?://popcorntimes\.tv/[^/]+/m/([^/]+)/([^/?#&]+)").captures(url)?;
    Some((c[1].to_string(), c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    ids(url).is_some()
}

/// ROT13 of the letters, then base64.
fn decode_loc(loc: &str) -> Option<String> {
    let rot: String = loc
        .chars()
        .map(|c| match c {
            'a'..='z' => (((c as u8 - b'a' + 13) % 26) + b'a') as char,
            'A'..='Z' => (((c as u8 - b'A' + 13) % 26) + b'A') as char,
            _ => c,
        })
        .collect();
    String::from_utf8(crate::extract::util::base64_decode(&rot)?).ok()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (id, display_id) = ids(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http.get_text(url, &[]).await?;
    let title = search(&page, &[r"<h1>([^<]+)"]).map(|t| html_unescape(t.trim())).or_else(|| meta(&page, &["ya:ovs:original_name"])).unwrap_or(display_id);
    let loc = search(&page, &[r#"PCTMLOC\s*=\s*"([^"]+)""#, r"PCTMLOC\s*=\s*'([^']+)'"])
        .ok_or_else(|| ExtractError::new("GEO_BLOCKED", "Popcorntimes: the page gives no video link here (the film plays only in Germany, or is gone)"))?;
    let video = decode_loc(&loc).ok_or_else(|| ExtractError::parse("Popcorntimes: unreadable video link"))?;
    let int_meta = |k: &str| meta(&page, &[k]).and_then(|v| v.trim().parse::<u32>().ok());
    let mut f = Format::http("mp4", &video, "mp4").header("Referer", url);
    f.width = int_meta("og:video:width");
    f.height = int_meta("og:video:height");
    f.tbr = int_meta("ya:ovs:bitrate").map(f64::from);
    Ok(Extracted::Video(Media {
        id,
        title,
        extractor: "Popcorntimes".into(),
        webpage_url: url.into(),
        description: search(&page, &[r#"(?s)<div[^>]+class=["']pt-movie-desc[^>]+>(.+?)</div>"#]).map(|d| clean_html(&d)).filter(|d| !d.is_empty()),
        uploader: meta(&page, &["video:director"]),
        upload_date: meta(&page, &["video:release_date"]).map(|d| d.replace('-', "")),
        duration: int_meta("video:duration").map(f64::from),
        thumbnail: search(&page, &[r#"<img[^>]+class=["']video-preview[^>]+\bsrc="([^"]+)""#]).or_else(|| meta(&page, &["og:image"])),
        formats: vec![f],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_loc() {
        assert_eq!(ids("https://popcorntimes.tv/de/m/A1XCFvz/haensel-und-gretel-opera-fantasy"), Some(("A1XCFvz".into(), "haensel-und-gretel-opera-fantasy".into())));
        // base64("https://x/a.mp4") = aHR0cHM6Ly94L2EubXA0, ROT13'd.
        assert_eq!(decode_loc("nUE0pUZ6Yl94Y2RhoKN0").as_deref(), Some("https://x/a.mp4"));
    }
}
