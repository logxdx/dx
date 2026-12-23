//! Erocast audio (`erocast.me/track/<id>[/<slug>]`): the page's `song_data_<id>` object gives the HLS audio and the
//! track's metadata.

use super::common::{media, search};
use crate::extract::util::{date_from_unix, json_after_re, jstr, ju64, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Result};
use regex::Regex;
use serde_json::Value;

fn track_id(url: &str) -> Option<String> {
    search(url, &[r"^https?://(?:www\.)?erocast\.me/track/([0-9]+)"])
}

pub fn matches(url: &str) -> bool {
    track_id(url).is_some()
}

fn song_data(page: &str, id: &str) -> Option<Value> {
    let re = Regex::new(&format!(r"<script>\s*var song_data_{id}\s*=")).ok()?;
    json_after_re(page, &re)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = track_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http.get_text(url, &[]).await?;
    let d = song_data(&page, &id).ok_or_else(|| ExtractError::unavailable("Erocast: no track data on the page"))?;
    let src = jstr(&d, &["file_url"]).or_else(|| jstr(&d, &["stream_url"])).ok_or_else(|| ExtractError::unavailable("Erocast: no stream link"))?;
    let title = jstr(&d, &["title"]).unwrap_or_else(|| id.clone());
    let mut m = media("Erocast", &id, &title, &jstr(&d, &["permalink_url"]).unwrap_or_else(|| url.to_string()));
    let mut f = Format::hls("hls", &src);
    f.ext = "m4a".into();
    m.formats = vec![f];
    m.age_limit = Some(18);
    m.description = jstr(&d, &["description"]);
    m.timestamp = jstr(&d, &["created_at"]).and_then(|t| unix_from_iso(&t));
    m.upload_date = m.timestamp.map(date_from_unix);
    m.uploader = jstr(&d, &["user", "name"]);
    m.uploader_id = d["user"]["id"].as_u64().map(|i| i.to_string()).or_else(|| jstr(&d, &["user", "id"]));
    m.duration = ju64(&d, &["duration"]).map(|x| x as f64);
    m.thumbnail = jstr(&d, &["artwork_url"]);
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_data() {
        assert_eq!(track_id("https://erocast.me/track/9787/f").as_deref(), Some("9787"));
        assert_eq!(track_id("https://www.erocast.me/track/9787").as_deref(), Some("9787"));
        assert!(track_id("https://erocast.me/clarissaisshy").is_none());
        let page = r#"<script>var song_data_9787 = {"id":9787,"file_url":"https:\/\/x\/track.m3u8","title":"T"};</script>"#;
        let d = song_data(page, "9787").unwrap();
        assert_eq!(jstr(&d, &["file_url"]).as_deref(), Some("https://x/track.m3u8"));
    }
}
