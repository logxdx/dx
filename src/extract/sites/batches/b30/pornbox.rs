//! Pornbox (`pornbox.com/application/watch-page/<id>`): the public `contents/<id>` record gives the metadata and
//! subtitles; the full video's stream list (`media/<media id>/stream`) needs a signed-in account that bought the scene
//! (or a free scene): pass `--cookies`. Without it the answer is LOGIN_REQUIRED.

use crate::extract::util::{date_from_unix, parse_duration, path_parts, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle};
use serde_json::Value;
use std::collections::BTreeMap;

fn video_id(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    if !matches!(u.host_str()?, "pornbox.com" | "www.pornbox.com") {
        return None;
    }
    let p = path_parts(url);
    match p.as_slice() {
        [a, w, id, ..] if a == "application" && w == "watch-page" && !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()) => Some(id.clone()),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// The full video's media id.
fn full_media(d: &Value) -> Option<u64> {
    d["medias"].as_array()?.iter().find(|m| m["title"].as_str() == Some("Full video")).and_then(|m| m["media_id"].as_u64())
}

/// Formats of a `stream` answer, worst first.
fn stream_formats(d: &Value) -> Vec<Format> {
    const ORDER: [&str; 6] = ["web", "vga", "hd", "1080p", "4k", "8k"];
    let mut out: Vec<Format> = d["qualities"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|q| {
            let src = q["src"].as_str().filter(|s| s.starts_with("http"))?;
            let id = q["quality"].as_str().map(str::to_string).or_else(|| q["quality"].as_u64().map(|n| n.to_string())).unwrap_or_else(|| "mp4".into());
            let mut f = Format::http(&id, src, "mp4");
            f.tbr = q["bitrate"].as_f64().map(|b| b / 1000.0);
            f.width = q["size"].as_str().and_then(|s| s.trim_end_matches(['p', 'P']).parse().ok());
            f.preference = ORDER.iter().position(|o| *o == id).map(|p| p as i32);
            Some(f)
        })
        .collect();
    out.sort_by_key(|f| f.preference.unwrap_or(-1));
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let d = http.get_json(&format!("https://pornbox.com/contents/{id}"), &[]).await?;
    if !d.is_object() {
        return Err(ExtractError::unavailable(format!("Pornbox: scene {id} not found")));
    }
    let mut subtitles = BTreeMap::new();
    for code in d["subtitles"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        subtitles.insert(
            code.to_string(),
            vec![Subtitle { url: format!("https://pornbox.com/contents/{id}/subtitles/{code}"), ext: "srt".into(), name: None }],
        );
    }
    let free = d["price"]["is_available_for_free"].as_bool().unwrap_or(false);
    let purchased = d["is_purchased"].as_bool().unwrap_or(false);
    if !(free || purchased) {
        return Err(ExtractError::login("Pornbox: you are either not signed in or have no access to this scene (pass --cookies from an account that has it)"));
    }
    let media = full_media(&d).ok_or_else(|| ExtractError::unavailable("Pornbox: the scene has no full video"))?;
    let stream = http
        .get_json(&format!("https://pornbox.com/media/{media}/stream"), &[])
        .await
        .map_err(|e| if e.code == "HTTP_FORBIDDEN" { ExtractError::login("Pornbox: this scene needs a signed-in account (pass --cookies)") } else { e })?;
    let formats = stream_formats(&stream);
    if formats.is_empty() {
        return Err(ExtractError::login("Pornbox: no stream for this account (pass --cookies from an account that has the scene)"));
    }
    let ts = d["studios"]["release_date"].as_str().or(d["publish_date"].as_str()).and_then(unix_from_iso);
    let mut tags: Vec<String> = d["niches"].as_array().into_iter().flatten().filter_map(|n| n["niche"].as_str().map(str::to_string)).collect();
    tags.dedup();
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: d["scene_name"].as_str().map(|s| s.trim().to_string()).unwrap_or(id),
        extractor: "Pornbox".into(),
        webpage_url: url.to_string(),
        description: d["small_description"].as_str().map(|s| s.trim().to_string()),
        uploader: d["studio"].as_str().map(str::to_string),
        duration: d["runtime"].as_str().and_then(parse_duration),
        thumbnail: d["player_poster"].as_str().map(str::to_string),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        tags,
        age_limit: Some(18),
        subtitles,
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links_and_answers() {
        assert_eq!(video_id("https://pornbox.com/application/watch-page/212108").as_deref(), Some("212108"));
        assert!(!matches("https://pornbox.com/application/watch-page/"));
        assert!(!matches("https://pornbox.com/application/studio/1"));
        let d = json!({"medias": [{"title": "Trailer", "media_id": 2}, {"title": "Full video", "media_id": 43008560}]});
        assert_eq!(full_media(&d), Some(43008560));
        let s = json!({"qualities": [{"src": "https://c/x_hd.mp4", "quality": "hd", "bitrate": 4000000, "size": "1280p"}, {"src": "https://c/x_web.mp4", "quality": "web", "size": "640p"}, {"quality": "4k"}]});
        let f = stream_formats(&s);
        assert_eq!(f.len(), 2);
        assert_eq!(f[0].format_id, "web");
        assert_eq!((f[1].width, f[1].tbr), (Some(1280), Some(4000.0)));
    }
}
