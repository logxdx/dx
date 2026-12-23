//! Brilliant Pala (`elearn.brilliantpala.org` and `classes.brilliantpala.org/courses/<course>/contents/<content>`):
//! course videos for signed-in students only (pass `--cookies`). The content API lists the HLS streams; their
//! requests carry `X-Key`, the SHA-256 of the signed-in username, as the site's player sends it to its AES key API.
//! A lesson with several streams is a playlist whose entries are `<page>#dx-item=<stream id>`.

use super::common::{item_link, re, split_item};
use crate::extract::util::jstr;
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::sync::OnceLock;

/// (subdomain, course id, content id).
fn parts(url: &str) -> Option<(String, String, String)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"^https?://(elearn|classes)\.brilliantpala\.org/courses/(\d+)/contents/(\d+)/?").captures(url)?;
    Some((c[1].to_string(), c[2].to_string(), c[3].to_string()))
}

pub fn matches(url: &str) -> bool {
    parts(url).is_some()
}

fn x_key(username: &str) -> String {
    Sha256::digest(username.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

/// The content's streams: (stream id, HLS link).
fn streams(content: &Value) -> Vec<(String, String)> {
    content["video"]["streams"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| {
            let id = s["id"].as_i64().map(|i| i.to_string()).or_else(|| jstr(s, &["id"]))?;
            Some((id, jstr(s, &["url"])?))
        })
        .collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (page, item) = split_item(url);
    let (sub, course, content) = parts(&page).ok_or_else(|| ExtractError::unsupported(url))?;
    let video_id = format!("{course}-{content}");
    let (final_url, html) = http.get_text(&page, &[]).await?;
    if final_url.contains("/login") {
        return Err(ExtractError::login("Brilliant Pala: course videos need a signed-in student account (pass --cookies)"));
    }
    static USER: OnceLock<regex::Regex> = OnceLock::new();
    let username = re(&USER, r#""username"\s*:\s*"([^"]+)""#)
        .captures(&html)
        .map(|c| c[1].to_string())
        .ok_or_else(|| ExtractError::login("Brilliant Pala: not signed in (pass --cookies)"))?;
    let content_json = http.get_json(&format!("https://{sub}.brilliantpala.org/api/v2.4/contents/{content}/"), &[]).await?;
    let title = jstr(&content_json, &["title"]).unwrap_or_else(|| video_id.clone());
    let list = streams(&content_json);
    if list.is_empty() {
        return Err(ExtractError::unavailable("Brilliant Pala: this content has no video stream"));
    }
    if list.len() > 1 && item.is_none() {
        return Ok(Extracted::Playlist(Playlist {
            id: video_id,
            title: title.clone(),
            extractor: "Brilliantpala".into(),
            webpage_url: page.clone(),
            entries: list.iter().map(|(id, _)| Entry { url: item_link(&page, id), id: Some(id.clone()), title: Some(title.clone()), ..Default::default() }).collect(),
            ..Default::default()
        }));
    }
    let (id, hls) = match &item {
        Some(want) => list.into_iter().find(|(id, _)| id == want).ok_or_else(|| ExtractError::unavailable("Brilliant Pala: no such stream in this lesson"))?,
        None => list.into_iter().next().unwrap_or_default(),
    };
    Ok(Extracted::Video(Media {
        id,
        title,
        extractor: if sub == "elearn" { "Brilliantpala:Elearn" } else { "Brilliantpala:Classes" }.into(),
        webpage_url: page,
        formats: vec![Format::hls("hls", &hls).header("X-Key", &x_key(&username))],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links_and_streams() {
        assert_eq!(parts("https://elearn.brilliantpala.org/courses/42/contents/12345/"), Some(("elearn".into(), "42".into(), "12345".into())));
        assert!(matches("https://classes.brilliantpala.org/courses/416/contents/25445/"));
        assert!(!matches("https://www.brilliantpala.org/courses/416/contents/25445/"));
        assert_eq!(x_key("abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        let c = json!({"title": "Motion", "video": {"streams": [{"id": 9128, "url": "https://cdn/x.m3u8"}, {"id": null, "url": "u"}]}});
        assert_eq!(streams(&c), vec![("9128".to_string(), "https://cdn/x.m3u8".to_string())]);
    }
}
