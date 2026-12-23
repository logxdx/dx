//! STVR, formerly RTVS (Slovak public TV and radio): an archive recording (`rtvs.sk/televizia/archiv/<show>/<id>`,
//! `stvr.sk/radio/archiv/<show>/<id>`); the page's player iframe names the JSON that holds the recording's HLS (TV) or
//! MP3 (radio) and its details.

use super::common::{captures, media, search};
use crate::extract::util::{abs_url, date_from_unix, html_unescape, jstr, parse_duration, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Result};
use serde_json::Value;

const VALID: &str = r"^https?://(?:www\.)?(?:rtvs|stvr)\.sk/(?:radio|televizia)/archiv(?:/\d+)?/(\d+)/?(?:[#?]|$)";

pub fn matches(url: &str) -> bool {
    captures(VALID, url).is_some()
}

/// `2015-04-09 05:05` as a Unix time (read as UTC, as yt-dlp does).
fn timestamp(s: &str) -> Option<i64> {
    unix_from_iso(&s.trim().replace(' ', "T"))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = captures(VALID, url).and_then(|c| c[1].clone()).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page_url, html) = http.get_text(url, &[]).await?;
    let iframe_id = search(&html, &[r#"<iframe[^>]+id\s*=\s*"player_[^_]+_([0-9]+)""#])
        .ok_or_else(|| ExtractError::unavailable("STVR: no player on this page"))?;
    let iframe = search(&html, &[&format!(r#"<iframe[^>]+id\s*=\s*"player_[^_]+_{iframe_id}"[^>]+src\s*=\s*"([^"]+)""#)])
        .map(|s| abs_url(&html_unescape(&s)))
        .ok_or_else(|| ExtractError::unavailable("STVR: no player on this page"))?;
    let (_, player) = http.get_text(&iframe, &[("Referer", &page_url)]).await?;
    let json_url = search(&player, &[r#"var\s+url\s*=\s*"([^"]+)"\s*\+\s*ruurl"#])
        .ok_or_else(|| ExtractError::unavailable("STVR: the player names no recording"))?;
    let mut data = http.get_json(&format!("https:{json_url}b=mozilla&p=win&v=97&f=0&d=1"), &[("Referer", &iframe)]).await?;
    if data["clip"].is_object() {
        data["playlist"] = Value::Array(vec![data["clip"].clone()]);
    }
    let clip = &data["playlist"][0];
    let src = jstr(clip, &["sources", "0", "src"]).ok_or_else(|| ExtractError::unavailable("STVR: this recording has no stream"))?;
    let f = if jstr(clip, &["sources", "0", "type"]).as_deref() == Some("audio/mp3") || src.contains(".mp3") {
        Format::http("mp3", &src, "mp3").audio_only("mp3")
    } else {
        Format::hls("hls", &src)
    };
    let ts = jstr(clip, &["datetime_create"]).and_then(|s| timestamp(&s));
    let mut m = media(&id, &jstr(clip, &["title"]).unwrap_or_else(|| id.clone()), "stvr", &page_url, vec![f]);
    m.description = jstr(clip, &["description"]).map(|d| d.trim().to_string()).filter(|d| !d.is_empty());
    m.duration = jstr(clip, &["length"]).and_then(|d| parse_duration(&d));
    m.thumbnail = jstr(clip, &["image"]);
    m.timestamp = ts;
    m.upload_date = ts.map(date_from_unix);
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_times() {
        let id = |u: &str| captures(VALID, u).and_then(|c| c[1].clone());
        assert_eq!(id("http://www.rtvs.sk/radio/archiv/11224/414872").as_deref(), Some("414872"));
        assert_eq!(id("http://www.rtvs.sk/televizia/archiv/8249/63118").as_deref(), Some("63118"));
        assert_eq!(id("https://www.rtvs.sk/televizia/archiv/18083?utm_source=web").as_deref(), Some("18083"));
        assert_eq!(id("https://www.stvr.sk/radio/archiv/11224/414872").as_deref(), Some("414872"));
        assert!(!matches("https://www.stvr.sk/televizia/archiv/8249/63118/extra"));
        assert_eq!(timestamp("2015-04-09 05:05"), Some(1428555900));
    }
}
