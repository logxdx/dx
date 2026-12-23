//! MATCHi TV padel/tennis court recordings (`matchi.tv/watch?s=<id>`): the stream's HLS playlist is at a fixed
//! padelgo.tv link; the page's Next.js `loadedMedia` names the court and start time.

use super::common::{next_data, re};
use crate::extract::util::{date_from_iso, jstr, query_param};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;
use std::sync::OnceLock;

fn video_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    if !re(&RE, r"^https?://(?:www\.)?matchi\.tv/watch/?\?(?:[^#]+&)?s=[0-9a-zA-Z]+").is_match(url) {
        return None;
    }
    query_param(url, "s").filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric()))
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn media(id: String, loaded: &Value, url: &str) -> Media {
    let start = jstr(loaded, &["startDateTime"]);
    let title: Vec<String> = [jstr(loaded, &["courtDescription"]), start.clone()].into_iter().flatten().filter(|s| !s.is_empty()).collect();
    Media {
        title: if title.is_empty() { id.clone() } else { title.join(" ") },
        extractor: "MatchiTV".into(),
        webpage_url: url.to_string(),
        thumbnail: Some(format!("https://thumbnails.padelgo.tv/{id}.jpg")),
        upload_date: start.as_deref().and_then(date_from_iso),
        formats: vec![Format::hls("hls", &format!("https://streams.padelgo.tv/v2/streams/m3u8/{id}/anonymous/playlist.m3u8"))],
        id,
        ..Default::default()
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let loaded = match http.get_text(url, &[]).await {
        Ok((_, html)) => next_data(&html).map(|d| d["props"]["pageProps"]["loadedMedia"].clone()).filter(Value::is_object),
        Err(_) => None,
    }
    .unwrap_or_default();
    Ok(Extracted::Video(media(id, &loaded, url)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls_and_parse() {
        assert_eq!(video_id("https://matchi.tv/watch?s=0euhjzrxsjm").as_deref(), Some("0euhjzrxsjm"));
        assert_eq!(video_id("https://matchi.tv/watch/?x=1&s=FkKDJ9SvAx1").as_deref(), Some("FkKDJ9SvAx1"));
        assert!(!matches("https://matchi.tv/watch"));
        let m = media("0euhjzrxsjm".into(), &json!({"courtDescription": "Court 2 at Stratford Padel Club", "startDateTime": "2024-07-13T18:32:24"}), "u");
        assert_eq!(m.title, "Court 2 at Stratford Padel Club 2024-07-13T18:32:24");
        assert_eq!(m.upload_date.as_deref(), Some("20240713"));
    }
}
