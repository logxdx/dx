//! Yappy (`yappy.media/profile/<id>` profiles, `yappy.media/video/<id>` clips): short videos from Rutube's Yappy.
//! A profile lists its clips through `/api/video/list/<id>?page=<n>`; a clip's `/api/video/<id>` answer has the MP4
//! links (`videoLinks` sd/hd/fullHd, or the older single `link`, whose `-wm.mp4` watermarked file has a clean twin)
//! and the clip's sound as an MP3.

use super::common::re;
use crate::extract::util::{date_from_unix, jnum, jstr, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;
use std::sync::OnceLock;

fn profile(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://yappy\.media/profile/(\w+)").captures(url).map(|c| c[1].to_string())
}

fn video(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://yappy\.media/video/(\w+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    profile(url).is_some() || video(url).is_some()
}

fn formats(v: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    for (i, q) in ["sd", "hd", "fullHd"].iter().enumerate() {
        if let Some(u) = jstr(&v["videoLinks"], &[q]) {
            let mut f = Format::http(q, &u, "mp4");
            f.preference = Some(i as i32);
            out.push(f);
        }
    }
    if let Some(u) = jstr(v, &["link"]).filter(|u| u.starts_with("http")) {
        if let Some(clean) = u.strip_suffix("-wm.mp4") {
            let mut f = Format::http("watermarked", &u, "mp4");
            f.format_note = Some("Watermarked".into());
            f.preference = Some(-10);
            out.push(f);
            out.push(Format::http("mp4", &format!("{clean}.mp4"), "mp4"));
        } else {
            out.push(Format::http("mp4", &u, "mp4"));
        }
    }
    if let Some(a) = jstr(&v["audio"], &["link"]) {
        out.push(Format::http("audio", &a, "mp3").audio_only("mp3"));
    }
    out
}

fn media_from(v: &Value, id: &str, url: &str) -> Media {
    let ts = jstr(v, &["publishedAt"]).and_then(|t| unix_from_iso(&t));
    let desc = jstr(v, &["description"]);
    Media {
        id: id.to_string(),
        title: desc.clone().map(|d| d.lines().next().unwrap_or("").chars().take(100).collect()).filter(|t: &String| !t.is_empty()).unwrap_or_else(|| id.to_string()),
        extractor: "Yappy".into(),
        webpage_url: url.to_string(),
        description: desc,
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        view_count: jnum(v, &["viewsCount"]).map(|n| n as u64),
        like_count: jnum(v, &["likesCount"]).map(|n| n as u64),
        uploader: jstr(&v["creator"], &["firstName"]).or_else(|| jstr(&v["creator"], &["nickname"])),
        uploader_id: jstr(&v["creator"], &["uuid"]).or_else(|| jstr(&v["creator"], &["nickname"])),
        thumbnail: jstr(v, &["thumbnail"]),
        tags: v["categories"].as_array().into_iter().flatten().filter_map(|c| jstr(c, &["name"])).collect(),
        formats: formats(v),
        ..Default::default()
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(id) = video(url) {
        let v = http.get_json(&format!("https://yappy.media/api/video/{id}"), &[]).await?;
        let m = media_from(&v, &id, url);
        if m.formats.is_empty() {
            return Err(ExtractError::unavailable("Yappy: this clip has no video file"));
        }
        return Ok(Extracted::Video(m));
    }
    let pid = profile(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let mut entries = Vec::new();
    let mut title = None;
    for page in 1..=500 {
        let v = http.get_json(&format!("https://yappy.media/api/video/list/{pid}?page={page}"), &[]).await?;
        let results = v["results"].as_array().cloned().unwrap_or_default();
        for r in &results {
            let Some(id) = jstr(r, &["uuid"]) else { continue };
            title = title.or_else(|| jstr(&r["creator"], &["nickname"]));
            entries.push(Entry { url: format!("https://yappy.media/video/{id}"), id: Some(id), title: jstr(r, &["description"]), ..Default::default() });
        }
        if results.is_empty() || v["next"].is_null() {
            break;
        }
    }
    Ok(Extracted::Playlist(Playlist {
        id: pid.clone(),
        title: title.unwrap_or(pid),
        extractor: "YappyProfile".into(),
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
    fn links_and_clip() {
        assert_eq!(profile("https://yappy.media/profile/59a0c8c485e5410b9c43474bf4c6a373").as_deref(), Some("59a0c8c485e5410b9c43474bf4c6a373"));
        assert_eq!(video("https://yappy.media/video/47fea6d8586f48d1a0cf96a7342aabd2").as_deref(), Some("47fea6d8586f48d1a0cf96a7342aabd2"));
        assert!(!matches("https://yappy.media/en-IN/streams"));
        let v = json!({"link": "https://x/a-wm.mp4", "audio": {"link": "https://x/a.mp3"}, "description": "Куда нажимать?\nmore", "publishedAt": "2022-08-31T00:00:00+03:00"});
        let m = media_from(&v, "id", "u");
        assert_eq!(m.title, "Куда нажимать?");
        assert_eq!(m.formats.len(), 3);
        assert_eq!(m.formats[1].url, "https://x/a.mp4");
        assert_eq!(m.upload_date.as_deref(), Some("20220830"));
        let v = json!({"videoLinks": {"sd": "https://x/s.mp4", "fullHd": "https://x/f.mp4"}});
        assert_eq!(formats(&v).iter().map(|f| f.format_id.as_str()).collect::<Vec<_>>(), vec!["sd", "fullHd"]);
    }
}
