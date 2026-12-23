//! Hype Machine tracks (`hypem.com/track/<id>`): the page's `displayList-data` JSON names the track and its key; the
//! `serve/source` endpoint answers the MP3 link.

use super::common::{re, search};
use crate::extract::util::{date_from_unix, jnum, jstr};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use std::sync::OnceLock;

fn track_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?hypem\.com/track/([0-9a-z]{5})").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    track_id(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = track_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html, cookies) = http.get_with_cookies(url, &[]).await?;
    let data = search(&html, &[r#"(?s)<script\s+type="application/json"\s+id="displayList-data">(.+?)</script>"#])
        .and_then(|s| serde_json::from_str::<serde_json::Value>(s.trim()).ok())
        .ok_or_else(|| ExtractError::unavailable("Hype Machine: track not found"))?;
    let track = &data["tracks"][0];
    let id = jstr(track, &["id"]).unwrap_or(id);
    let key = jstr(track, &["key"]).ok_or_else(|| ExtractError::parse("Hype Machine: no track key"))?;
    // The source endpoint checks the session cookie the track page set.
    let cookie = cookies.join("; ");
    let mut headers = vec![("Content-Type", "application/json"), ("Referer", url)];
    if !cookie.is_empty() {
        headers.push(("Cookie", cookie.as_str()));
    }
    let src = http.get_json(&format!("https://hypem.com/serve/source/{id}/{key}"), &headers).await?;
    let file = jstr(&src, &["url"]).ok_or_else(|| ExtractError::unavailable("Hype Machine: no source for this track"))?;
    let title = jstr(track, &["song"]).unwrap_or_else(|| id.clone());
    let ts = jnum(track, &["ts"]).map(|t| t as i64);
    Ok(Extracted::Video(Media {
        id,
        title,
        extractor: "hypem".into(),
        webpage_url: url.to_string(),
        uploader: jstr(track, &["artist"]),
        duration: jnum(track, &["time"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        formats: vec![Format::http("mp3", &file, "mp3").audio_only("mp3")],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(track_id("http://hypem.com/track/1v6ga/BODYWORK+-+TAME").as_deref(), Some("1v6ga"));
        assert!(!matches("https://hypem.com/popular"));
    }
}
