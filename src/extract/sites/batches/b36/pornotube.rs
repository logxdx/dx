//! PornoTube clips (`pornotube.com/.../video/<id>`), served by AEBN: an anonymous "Clip Application" token from AEBN's
//! auth API unlocks the clip's MP4 delivery link and its metadata. (Since 2026 the site sends visitors through an
//! age-verification gate and AEBN's old clip API answers 404; dx then says so instead of guessing.)

use super::common::re;
use crate::extract::util::{date_from_unix, jnum, jstr};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::{json, Value};
use std::sync::OnceLock;

fn video_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:\w+\.)?pornotube\.com/(?:[^?#]*?)/video/([0-9]+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

const FIELDS: &str = "title,description,startSecond,endSecond,publishDate,studios{name},categories{name},movieId,primaryImageNumber";

fn gone(e: ExtractError) -> ExtractError {
    if e.code == "NOT_FOUND" {
        ExtractError::unavailable("PornoTube: AEBN's clip API no longer answers (the site now requires age verification)")
    } else {
        e
    }
}

fn media_from(id: String, info: &Value, video_url: &str, page: &str) -> Media {
    let ts = jnum(info, &["publishDate"]).map(|t| (t / 1000.0) as i64);
    let start = jnum(info, &["startSecond"]).filter(|s| *s > 0.0);
    let end = jnum(info, &["endSecond"]).filter(|s| *s > 0.0);
    let thumbnail = match (jnum(info, &["movieId"]), jnum(info, &["primaryImageNumber"])) {
        (Some(m), Some(n)) if m > 0.0 && n > 0.0 => Some(format!("http://pic.aebn.net/dis/t/{m}/{m}_{:08}.jpg", n as u64)),
        _ => None,
    };
    Media {
        title: jstr(info, &["title"]).unwrap_or_else(|| id.clone()),
        id,
        extractor: "pornotube".into(),
        webpage_url: page.to_string(),
        description: jstr(info, &["description"]),
        duration: start.zip(end).map(|(s, e)| e - s),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        uploader: jstr(info, &["studios", "0", "name"]),
        thumbnail,
        tags: info["categories"].as_array().map(|a| a.iter().filter_map(|c| jstr(c, &["name"])).collect()).unwrap_or_default(),
        age_limit: Some(18),
        formats: vec![Format::http("mp4", video_url, "mp4")],
        ..Default::default()
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let auth = http
        .post_json(
            "https://api.aebn.net/auth/v2/origins/authenticate",
            &json!({"credentials": "Clip Application"}),
            &[("Origin", "http://www.pornotube.com")],
        )
        .await
        .map_err(gone)?;
    let token = jstr(&auth, &["tokenKey"]).ok_or_else(|| ExtractError::parse("PornoTube: no AEBN token"))?;
    let delivery = http
        .get_json(&format!("https://api.aebn.net/delivery/v1/clips/{id}/MP4"), &[("Authorization", &token)])
        .await
        .map_err(gone)?;
    let video_url = jstr(&delivery, &["mediaUrl"]).ok_or_else(|| ExtractError::unavailable("PornoTube: no video link"))?;
    let info = http
        .get_json(&format!("https://api.aebn.net/content/v2/clips/{id}?fields={FIELDS}"), &[("Authorization", &token)])
        .await
        .map_err(gone)?;
    let info = if info.is_array() { info[0].clone() } else { info };
    Ok(Extracted::Video(media_from(id, &info, &video_url, url)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_metadata() {
        assert_eq!(
            video_id("http://www.pornotube.com/orientation/straight/video/4964/title/weird-hot-and-wet-science").as_deref(),
            Some("4964")
        );
        assert!(!matches("https://www.pornotube.com/orientation/straight"));
        let info = json!({"title":"Weird Hot and Wet Science","publishDate":1417582800000u64,"startSecond":10,"endSecond":70,
            "studios":[{"name":"Alpha Blue Archives"}],"categories":[{"name":"Adult Humor"}],"movieId":123,"primaryImageNumber":4});
        let m = media_from("4964".into(), &info, "https://x/v.mp4", "https://p");
        assert_eq!(m.upload_date.as_deref(), Some("20141203"));
        assert_eq!(m.duration, Some(60.0));
        assert_eq!(m.thumbnail.as_deref(), Some("http://pic.aebn.net/dis/t/123/123_00000004.jpg"));
        assert_eq!(m.uploader.as_deref(), Some("Alpha Blue Archives"));
    }
}
