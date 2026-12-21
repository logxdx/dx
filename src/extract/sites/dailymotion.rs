//! Dailymotion: videos (`dailymotion.com/video/<id>`, `dai.ly/<id>`, player embeds) through the player's metadata
//! endpoint, which hands out an HLS master playlist and subtitle links.

use crate::extract::util::{date_from_unix, host, jnum, jstr, path_parts, query_param};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle, Thumbnail};
use serde_json::Value;

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn video_id(url: &str) -> Option<String> {
    let h = host(url);
    let parts = path_parts(url);
    let ok = |s: &str| (s.len() >= 5 && s.chars().all(|c| c.is_ascii_alphanumeric())).then(|| s.to_string());
    if h == "dai.ly" {
        return parts.first().and_then(|s| ok(s));
    }
    if !h.ends_with("dailymotion.com") {
        return None;
    }
    if let Some(v) = query_param(url, "video") {
        return ok(&v);
    }
    let i = parts.iter().position(|p| p == "video")?;
    // `/video/x5kesuj_office-christmas-party...`: the id is before the first `_`.
    parts.get(i + 1).and_then(|s| ok(s.split('_').next().unwrap_or(s)))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let d: Value = http.get_json(&format!("https://www.dailymotion.com/player/metadata/video/{id}"), &[]).await?;
    if let Some(msg) = jstr(&d, &["error", "message"]).or_else(|| jstr(&d, &["error", "title"])) {
        return Err(ExtractError::unavailable(format!("Dailymotion: {msg}")));
    }
    let mut formats = Vec::new();
    if let Some(q) = d.get("qualities").and_then(Value::as_object) {
        for (name, list) in q {
            for (k, item) in list.as_array().into_iter().flatten().enumerate() {
                let (Some(u), Some(t)) = (jstr(item, &["url"]), jstr(item, &["type"])) else { continue };
                if t.contains("mpegURL") {
                    formats.push(Format::hls(&format!("hls-{name}{}", if k > 0 { format!("-{k}") } else { String::new() }), &u));
                } else if t.starts_with("video/mp4") {
                    let mut f = Format::http(&format!("http-{name}"), &u, "mp4");
                    f.height = name.parse().ok();
                    formats.push(f);
                }
            }
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Dailymotion returned no streams (private, geo-blocked or removed)"));
    }
    let mut subtitles = std::collections::BTreeMap::new();
    if let Some(subs) = d.pointer("/subtitles/data").and_then(Value::as_object) {
        for (lang, s) in subs {
            let list: Vec<Subtitle> = s["urls"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(|u| Subtitle { url: u.to_string(), ext: if u.ends_with(".vtt") { "vtt".into() } else { "srt".into() }, name: jstr(s, &["label"]) })
                .collect();
            if !list.is_empty() {
                subtitles.insert(lang.clone(), list);
            }
        }
    }
    let mut thumbnails: Vec<Thumbnail> = d
        .get("posters")
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .filter_map(|(h, u)| Some(Thumbnail { url: u.as_str()?.to_string(), height: h.parse().ok(), width: None }))
                .collect()
        })
        .unwrap_or_default();
    thumbnails.sort_by_key(|t| t.height.unwrap_or(0));
    let ts = jnum(&d, &["created_time"]).map(|t| t as i64);
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(&d, &["title"]).unwrap_or_else(|| id.clone()),
        extractor: "dailymotion".into(),
        webpage_url: format!("https://www.dailymotion.com/video/{id}"),
        uploader: jstr(&d, &["owner", "screenname"]),
        uploader_id: jstr(&d, &["owner", "username"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jnum(&d, &["duration"]),
        thumbnail: thumbnails.last().map(|t| t.url.clone()),
        thumbnails,
        is_live: d.get("is_live").and_then(Value::as_bool),
        age_limit: d.get("explicit").and_then(Value::as_bool).map(|e| if e { 18 } else { 0 }),
        formats,
        subtitles,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn ids() {
        assert_eq!(super::video_id("http://www.dailymotion.com/video/x5kesuj_office-christmas").as_deref(), Some("x5kesuj"));
        assert_eq!(super::video_id("https://geo.dailymotion.com/player.html?video=x89eyek&mute=true").as_deref(), Some("x89eyek"));
        assert_eq!(super::video_id("https://dai.ly/x5kesuj").as_deref(), Some("x5kesuj"));
        assert_eq!(super::video_id("https://www.dailymotion.com/embed/video/x5kesuj").as_deref(), Some("x5kesuj"));
        assert_eq!(super::video_id("https://www.dailymotion.com/us"), None);
    }
}
