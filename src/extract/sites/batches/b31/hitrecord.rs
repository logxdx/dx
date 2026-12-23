//! HITRECORD (`hitrecord.org/records/<id>`): the record API gives the MP4 and its metadata.

use super::common::clean_html;
use crate::extract::util::{jnum, jstr, ju64, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

fn record_id(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    if u.host_str()?.trim_start_matches("www.") != "hitrecord.org" {
        return None;
    }
    match path_parts(url).as_slice() {
        [r, id, ..] if r == "records" && !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()) => Some(id.clone()),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    record_id(url).is_some()
}

fn media(v: &Value, id: &str, url: &str) -> Result<Media> {
    let title = jstr(v, &["title"]).ok_or_else(|| ExtractError::unavailable("HITRECORD: this record does not exist"))?;
    let mp4 = jstr(v, &["source_url", "mp4_url"]).ok_or_else(|| ExtractError::unavailable("HITRECORD: this record has no video"))?;
    let ts = jnum(v, &["created_at_i"]).map(|t| t as i64);
    Ok(Media {
        id: id.to_string(),
        title,
        extractor: "HitRecord".into(),
        webpage_url: url.to_string(),
        description: jstr(v, &["body"]).and_then(|b| clean_html(&b)),
        duration: jnum(v, &["duration"]).map(|d| d / 1000.0),
        timestamp: ts,
        upload_date: ts.map(crate::extract::util::date_from_unix),
        uploader: jstr(v, &["user", "username"]),
        uploader_id: v["user"]["id"].as_u64().map(|n| n.to_string()).or_else(|| jstr(v, &["user", "id"])),
        view_count: ju64(v, &["total_views_count"]),
        like_count: ju64(v, &["hearts_count"]),
        thumbnail: jstr(v, &["cover_url"]).filter(|u| u.starts_with("http")),
        tags: v["tags"].as_array().into_iter().flatten().filter_map(|t| jstr(t, &["text"])).collect(),
        formats: vec![Format::http("mp4", &mp4, "mp4")],
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = record_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let v = http.get_json(&format!("https://hitrecord.org/api/web/records/{id}"), &[]).await?;
    Ok(Extracted::Video(media(&v, &id, url)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(record_id("https://hitrecord.org/records/2954362").as_deref(), Some("2954362"));
        assert!(!matches("https://hitrecord.org/users/2954362"));
    }

    #[test]
    fn parse() {
        let v: Value = serde_json::from_str(r#"{"title":"A","source_url":{"mp4_url":"https://x/a.mp4"},"duration":139327,"created_at_i":1471557582,"user":{"id":362811,"username":"Zuzi.C12"},"tags":[{"text":"aclu"},{"x":1}],"body":"<p>Hi</p>"}"#).unwrap();
        let m = media(&v, "2954362", "u").unwrap();
        assert_eq!(m.duration, Some(139.327));
        assert_eq!(m.uploader_id.as_deref(), Some("362811"));
        assert_eq!(m.upload_date.as_deref(), Some("20160818"));
        assert_eq!(m.tags, vec!["aclu"]);
        assert_eq!(m.description.as_deref(), Some("Hi"));
    }
}
