//! Coub (`coub.com/view/<id>`, `coub.com/embed/<id>`) through its public API: the silent video loop, its audio
//! track, and the shared looped video with sound.

use crate::extract::util::{date_from_unix, host, jnum, jstr, ju64, path_parts, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

pub fn matches(url: &str) -> bool {
    coub_id(url).is_some()
}

fn coub_id(url: &str) -> Option<String> {
    if host(url) != "coub.com" {
        return None;
    }
    match path_parts(url).as_slice() {
        [kind, id, ..] if matches!(kind.as_str(), "view" | "embed" | "coubs") && id.chars().all(|c| c.is_ascii_alphanumeric()) => Some(id.clone()),
        _ => None,
    }
}

fn formats_from(fv: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    let rank = |q: &str| match q {
        "higher" => 3,
        "high" => 2,
        "med" => 1,
        _ => 0,
    };
    let mut seen = std::collections::HashSet::new();
    for kind in ["video", "audio"] {
        for (q, item) in fv["html5"][kind].as_object().into_iter().flatten() {
            let Some(u) = jstr(item, &["url"]) else { continue };
            if !seen.insert(u.clone()) {
                continue;
            }
            let ext = crate::extract::util::url_ext(&u).unwrap_or_else(|| "mp4".into());
            let mut f = Format::http(&format!("html5-{kind}-{q}"), &u, &ext);
            f.filesize = ju64(item, &["size"]);
            if kind == "audio" {
                f = f.audio_only(if ext == "mp3" { "mp3" } else { "unknown" });
                f.abr = Some(rank(q) as f64);
            } else {
                f.acodec = Some("none".into());
            }
            out.push(f);
        }
    }
    if let Some(u) = jstr(fv, &["share", "default"]) {
        let mut f = Format::http("share", &u, "mp4");
        f.preference = Some(-1); // Looped to the audio's length, re-encoded.
        out.push(f);
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = coub_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let d = http.get_json(&format!("https://coub.com/api/v2/coubs/{id}.json"), &[]).await?;
    if let Some(e) = jstr(&d, &["error"]) {
        return Err(ExtractError::unavailable(format!("Coub: {e}")));
    }
    let formats = formats_from(&d["file_versions"]);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Coub has no file for this coub"));
    }
    let ts = jstr(&d, &["published_at"]).or_else(|| jstr(&d, &["created_at"])).and_then(|t| unix_from_iso(&t));
    Ok(Extracted::Video(Media {
        id: jstr(&d, &["permalink"]).unwrap_or(id.clone()),
        title: jstr(&d, &["title"]).unwrap_or(id.clone()),
        extractor: "coub".into(),
        webpage_url: format!("https://coub.com/view/{id}"),
        uploader: jstr(&d, &["channel", "title"]),
        uploader_id: jstr(&d, &["channel", "permalink"]),
        duration: jnum(&d, &["duration"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        view_count: ju64(&d, &["views_count"]),
        like_count: ju64(&d, &["likes_count"]),
        age_limit: d.get("age_restricted").and_then(Value::as_bool).map(|a| if a { 18 } else { 0 }),
        thumbnail: jstr(&d, &["picture"]),
        tags: d["tags"].as_array().map(|a| a.iter().filter_map(|t| jstr(t, &["title"])).collect()).unwrap_or_default(),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_files() {
        assert_eq!(coub_id("http://coub.com/view/5u5n1").as_deref(), Some("5u5n1"));
        assert_eq!(coub_id("https://coub.com/embed/5u5n1?muted=false").as_deref(), Some("5u5n1"));
        assert_eq!(coub_id("https://coub.com/community/animals"), None);
        let fv = serde_json::json!({"html5":{"video":{"high":{"url":"https://c/v_big.mp4","size":10},"med":{"url":"https://c/v_med.mp4"}},
            "audio":{"high":{"url":"https://c/a.mp3"},"med":{"url":"https://c/a.mp3"}}},"share":{"default":"https://c/s.mp4"}});
        let f = formats_from(&fv);
        assert_eq!(f.len(), 4);
        assert!(f.iter().filter(|f| f.is_audio_only()).count() == 1);
        assert!(f.iter().any(|f| f.format_id == "html5-video-high" && f.is_video_only()));
    }
}
