//! Studyflix (German study videos): `studyflix.de/<subject>/<slug>-<id>`; the page's player element carries the
//! video's HLS link, title, duration and poster in its `up-data` attribute.

use super::common::{captures, media, search};
use crate::extract::util::{html_unescape, jstr, parse_duration};
use crate::extract::{ExtractError, Extracted, Format, Http, Result};

const VALID: &str = r"^https?://(?:www\.)?studyflix\.de/[^/?#]+/(?:[^/?#]+-)?(\d+)";

pub fn matches(url: &str) -> bool {
    captures(VALID, url).is_some()
}

/// The `video` object of the player element's `up-data` attribute.
fn player_data(html: &str) -> Option<serde_json::Value> {
    let tag = search(html, &[r#"(<div\b[^>]+\bclass="video-player-host"[^>]*>)"#])?;
    let raw = search(&tag, &[r#"\bup-data="([^"]*)""#, r"\bup-data='([^']*)'"])?;
    let v: serde_json::Value = serde_json::from_str(&html_unescape(&raw)).ok()?;
    Some(v["video"].clone()).filter(|v| v.is_object())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = captures(VALID, url).and_then(|c| c[1].clone()).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page_url, html) = http.get_text(url, &[]).await?;
    let v = player_data(&html).ok_or_else(|| ExtractError::unavailable("Studyflix: no video on this page"))?;
    let hls = v["stream_urls"]
        .as_array()
        .and_then(|a| a.iter().find_map(|s| s.as_str()))
        .map(str::to_string)
        .ok_or_else(|| ExtractError::unavailable("Studyflix: this video has no stream"))?;
    let mut m = media(&id, &jstr(&v, &["title"]).unwrap_or_else(|| id.clone()), "Studyflix", &page_url, vec![Format::hls("hls", &hls)]);
    m.duration = jstr(&v, &["duration"]).and_then(|d| parse_duration(&d));
    m.thumbnail = jstr(&v, &["poster_url"]).filter(|u| u.starts_with("http"));
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_player() {
        assert!(matches("https://studyflix.de/ingenieurwissenschaften/arbeit-und-energie-ii-371"));
        assert_eq!(
            captures(VALID, "https://studyflix.de/ingenieurwissenschaften/winkelgeschwindigkeit-1533").unwrap()[1].as_deref(),
            Some("1533")
        );
        assert!(!matches("https://studyflix.de/ingenieurwissenschaften"));
        let html = r#"<div class="video-player-host" data-player="" up-data="{&quot;video&quot;:{&quot;id&quot;:1533,&quot;title&quot;:&quot;Winkelgeschwindigkeit&quot;,&quot;duration&quot;:&quot;05:15&quot;,&quot;stream_urls&quot;:[&quot;https://videos.studyflix.de/video_1533/1557/1557.m3u8&quot;]}}">"#;
        let v = player_data(html).unwrap();
        assert_eq!(v["title"], "Winkelgeschwindigkeit");
        assert_eq!(parse_duration(v["duration"].as_str().unwrap()), Some(315.0));
    }
}
