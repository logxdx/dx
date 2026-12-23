//! Mirrativ (`mirrativ.com/live/<id>` lives and their archives, `mirrativ.com/user/<id>` a user's history). The live
//! API gives the live or archive HLS link; a live that is over without an archive answers NOT_LIVE (the API refuses
//! such lives with "You cannot perform this action right now"). The user history lists only lives that are on or
//! archived, as yt-dlp does (asking for the others gets the client banned for a while).

use super::common::re;
use crate::extract::util::{date_from_unix, jnum, jstr, meta};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;
use std::sync::OnceLock;

fn live_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?mirrativ\.com/live/([^/?#&]+)").captures(url).map(|c| c[1].to_string())
}

fn user_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?mirrativ\.com/user/(\d+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    live_id(url).is_some() || user_id(url).is_some()
}

fn api_error(v: &Value) -> Option<String> {
    jstr(v, &["status", "error"])
}

fn media_from(v: &Value, html: &str, id: &str, url: &str) -> Result<Media> {
    let hls = jstr(v, &["archive_url_hls"]).or_else(|| jstr(v, &["streaming_url_hls"]));
    let is_live = v["is_live"].as_i64().unwrap_or(0) != 0 || v["is_live"].as_bool() == Some(true);
    let Some(hls) = hls else {
        return Err(ExtractError::new("NOT_LIVE", "Mirrativ: neither the live nor an archive is available"));
    };
    static TITLE: OnceLock<regex::Regex> = OnceLock::new();
    let title = meta(html, &["og:title"])
        .or_else(|| re(&TITLE, r"<title>\s*(.+?) - Mirrativ\s*</title>").captures(html).map(|c| c[1].to_string()))
        .or_else(|| jstr(v, &["title"]))
        .unwrap_or_else(|| id.to_string());
    let ts = jnum(v, &["created_at"]).map(|n| n as i64);
    Ok(Media {
        id: id.to_string(),
        title,
        extractor: "mirrativ".into(),
        webpage_url: url.to_string(),
        description: jstr(v, &["description"]),
        uploader: jstr(&v["owner"], &["name"]),
        uploader_id: jstr(&v["owner"], &["user_id"]),
        duration: if is_live { None } else { jnum(v, &["ended_at"]).zip(jnum(v, &["started_at"])).map(|(e, s)| e - s) },
        view_count: jnum(v, &["total_viewer_num"]).map(|n| n as u64),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        is_live: Some(is_live),
        formats: vec![Format::hls("hls", &hls)],
        ..Default::default()
    })
}

fn history_entries(v: &Value) -> Vec<Entry> {
    v["lives"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|l| l["is_archive"].as_i64().unwrap_or(0) != 0 || l["is_live"].as_i64().unwrap_or(0) != 0)
        .filter_map(|l| {
            let id = jstr(l, &["live_id"])?;
            Some(Entry { url: format!("https://www.mirrativ.com/live/{id}"), id: Some(id), title: jstr(l, &["title"]), ..Default::default() })
        })
        .collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(id) = live_id(url) {
        let page = format!("https://www.mirrativ.com/live/{id}");
        let (_, html) = http.get_text(&page, &[]).await?;
        let v = http.get_json(&format!("https://www.mirrativ.com/api/live/live?live_id={id}"), &[("Referer", page.as_str())]).await?;
        if let Some(e) = api_error(&v) {
            return Err(ExtractError::new("NOT_LIVE", format!("Mirrativ says: {e} (the live is over without an archive, or unavailable)")));
        }
        return Ok(Extracted::Video(media_from(&v, &html, &id, url)?));
    }
    let uid = user_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let info = http.get_json(&format!("https://www.mirrativ.com/api/user/profile?user_id={uid}"), &[]).await.unwrap_or(Value::Null);
    if let Some(e) = api_error(&info) {
        return Err(ExtractError::unavailable(format!("Mirrativ says: {e}")));
    }
    let mut entries = Vec::new();
    let mut page = Some(1i64);
    while let Some(p) = page.filter(|p| *p <= 200) {
        let v = http.get_json(&format!("https://www.mirrativ.com/api/live/live_history?user_id={uid}&page={p}"), &[]).await?;
        if let Some(e) = api_error(&v) {
            return Err(ExtractError::unavailable(format!("Mirrativ says: {e}")));
        }
        if v["lives"].as_array().is_none_or(|a| a.is_empty()) {
            break;
        }
        entries.extend(history_entries(&v));
        page = v["next_page"].as_i64();
    }
    Ok(Extracted::Playlist(Playlist {
        id: uid.clone(),
        title: jstr(&info, &["name"]).unwrap_or(uid),
        extractor: "mirrativ:user".into(),
        webpage_url: url.to_string(),
        entries,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links_and_answers() {
        assert_eq!(live_id("https://mirrativ.com/live/UQomuS7EMgHoxRHjEhNiHw").as_deref(), Some("UQomuS7EMgHoxRHjEhNiHw"));
        assert_eq!(user_id("https://www.mirrativ.com/user/110943130").as_deref(), Some("110943130"));
        assert!(!matches("https://www.mirrativ.com/"));
        let v = json!({"archive_url_hls": "https://x/a.m3u8", "is_live": 0, "started_at": 100, "ended_at": 160, "owner": {"name": "n", "user_id": "1"}, "title": "t"});
        let m = media_from(&v, "<title>My live - Mirrativ</title>", "id", "u").unwrap();
        assert_eq!(m.title, "My live");
        assert_eq!(m.duration, Some(60.0));
        assert_eq!(m.is_live, Some(false));
        assert_eq!(media_from(&json!({"is_live": 0}), "", "id", "u").unwrap_err().code, "NOT_LIVE");
        let h = json!({"lives": [{"live_id": "a", "is_archive": 1, "is_live": 0}, {"live_id": "b", "is_archive": 0, "is_live": 0}]});
        assert_eq!(history_entries(&h).len(), 1);
    }
}
