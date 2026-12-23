//! Frontend Masters (`frontendmasters.com/courses/<course>/` with its lessons, `.../courses/<course>/<lesson>`, and a
//! lesson's video `api.frontendmasters.com/v1/kabuki/video/<hash>` or `frontendmasters:<hash>`): the course API lists
//! lessons and chapters openly; a lesson's video sources (WebM and MP4 at 360p/720p/1080p) are only given to a signed-in
//! subscriber's web player (use `--cookies`), otherwise LOGIN_REQUIRED.

use crate::extract::util::{jstr, parse_duration, path_parts};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle};
use serde_json::Value;
use std::collections::BTreeMap;

const API: &str = "https://api.frontendmasters.com/v1/kabuki";

enum Kind {
    Video(String),
    Lesson(String, String),
    Course(String),
}

fn kind(url: &str) -> Option<Kind> {
    if let Some(id) = url.strip_prefix("frontendmasters:") {
        return (!id.is_empty() && !id.contains('/')).then(|| Kind::Video(id.to_string()));
    }
    let u = url::Url::parse(url).ok()?;
    let h = u.host_str()?;
    let p = path_parts(url);
    match (h, p.as_slice()) {
        ("api.frontendmasters.com", [v, k, video, id, ..]) if v.starts_with('v') && k == "kabuki" && video == "video" => Some(Kind::Video(id.clone())),
        ("frontendmasters.com" | "www.frontendmasters.com", [c, course, lesson, ..]) if c == "courses" => Some(Kind::Lesson(course.clone(), lesson.clone())),
        ("frontendmasters.com" | "www.frontendmasters.com", [c, course]) if c == "courses" => Some(Kind::Course(course.clone())),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// The chapter names of a course (`lessonElements` holds them as strings between lesson indexes).
fn chapters(course: &Value) -> Vec<String> {
    course["lessonElements"].as_array().into_iter().flatten().filter_map(|e| e.as_str().map(str::to_string)).collect()
}

/// (video id, entry) of a lesson.
fn lesson_entry(id: &str, lesson: &Value, chapters: &[String]) -> Entry {
    let duration = jstr(lesson, &["timestamp"]).and_then(|t| {
        let c = regex::Regex::new(r"(\d{1,2}:\d{1,2}:\d{1,2})\s*-\s*(\d{1,2}:\d{1,2}:\d{1,2})").ok()?.captures(&t)?;
        Some(parse_duration(&c[2])? - parse_duration(&c[1])?)
    });
    let chapter = match (lesson["index"].as_i64(), lesson["elementIndex"].as_i64()) {
        (Some(i), Some(e)) if i < e => chapters.get((e - i - 1) as usize).cloned(),
        _ => None,
    };
    let title = jstr(lesson, &["title"]).unwrap_or_else(|| id.to_string());
    Entry {
        url: format!("{API}/video/{id}"),
        id: Some(id.to_string()),
        title: Some(match chapter {
            Some(c) => format!("{c} - {title}"),
            None => title,
        }),
        duration,
        ..Default::default()
    }
}

async fn course(http: &Http, name: &str, referer: &str) -> Result<Value> {
    http.get_json(&format!("{API}/courses/{name}"), &[("Referer", referer)]).await
}

async fn video(http: &Http, id: &str, url: &str, title: Option<String>) -> Result<Extracted> {
    let mut formats = Vec::new();
    let mut refused = None;
    for ext in ["webm", "mp4"] {
        for (q, w, h) in [("low", 480u32, 360u32), ("mid", 1280, 720), ("high", 1920, 1080)] {
            let (status, v) = http.get_json_status(&format!("{API}/video/{id}/source?f={ext}&r={h}"), &[("Referer", url)]).await?;
            if status >= 400 {
                // Keep the most telling refusal (403 explains who may play; 400 is a bare "bad request").
                if refused.is_none() || status == 401 || status == 403 {
                    refused = Some(jstr(&v, &["message"]).unwrap_or_else(|| format!("answered {status}")));
                }
                continue;
            }
            let Some(u) = jstr(&v, &["url"]).filter(|u| u.starts_with("http")) else { continue };
            let mut f = Format::http(&format!("{ext}-{q}"), &u, ext);
            f.width = Some(w);
            f.height = Some(h);
            formats.push(f);
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::login(format!(
            "Frontend Masters: the video source API answered \"{}\"; it serves only a signed-in subscriber's web player (use --cookies)",
            refused.unwrap_or_else(|| "no video source".into())
        )));
    }
    let mut subtitles = BTreeMap::new();
    subtitles.insert("en".to_string(), vec![Subtitle { url: format!("{API}/transcripts/{id}.vtt"), ext: "vtt".into(), name: None }]);
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title: title.unwrap_or_else(|| id.to_string()),
        extractor: "FrontendMasters".into(),
        webpage_url: url.to_string(),
        formats,
        subtitles,
        ..Default::default()
    }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Video(id) => video(http, &id, url, None).await,
        Kind::Lesson(name, lesson) => {
            let c = course(http, &name, url).await?;
            let chaps = chapters(&c);
            let (id, data) = c["lessonData"]
                .as_object()
                .and_then(|o| o.iter().find(|(_, d)| d["slug"].as_str() == Some(lesson.as_str())))
                .ok_or_else(|| ExtractError::unavailable(format!("Frontend Masters: no lesson {lesson} in this course")))?;
            let e = lesson_entry(id, data, &chaps);
            video(http, id, url, e.title).await
        }
        Kind::Course(name) => {
            let c = course(http, &name, url).await?;
            let chaps = chapters(&c);
            let mut lessons: Vec<(&String, &Value)> = c["lessonData"].as_object().map(|o| o.iter().collect()).unwrap_or_default();
            lessons.sort_by_key(|(_, d)| d["index"].as_i64().unwrap_or(i64::MAX));
            let entries: Vec<Entry> = lessons
                .into_iter()
                .filter(|(_, d)| d["slug"].as_str().is_some())
                .filter_map(|(k, d)| {
                    let id = jstr(d, &["hash"]).filter(|s| !s.is_empty()).or_else(|| jstr(d, &["statsId"]).filter(|s| !s.is_empty())).unwrap_or_else(|| k.clone());
                    Some(lesson_entry(&id, d, &chaps))
                })
                .collect();
            if entries.is_empty() {
                return Err(ExtractError::unavailable("Frontend Masters: no lessons in this course"));
            }
            Ok(Extracted::Playlist(Playlist {
                title: jstr(&c, &["title"]).unwrap_or_else(|| name.clone()),
                id: name,
                extractor: "FrontendMastersCourse".into(),
                webpage_url: url.to_string(),
                entries,
                ..Default::default()
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert!(matches!(kind("https://api.frontendmasters.com/v1/kabuki/video/a2qogef6ba"), Some(Kind::Video(i)) if i == "a2qogef6ba"));
        assert!(matches!(kind("frontendmasters:a2qogef6ba"), Some(Kind::Video(_))));
        assert!(matches!(kind("https://frontendmasters.com/courses/web-development/tools"), Some(Kind::Lesson(c, l)) if c == "web-development" && l == "tools"));
        assert!(matches!(kind("https://frontendmasters.com/courses/web-development/"), Some(Kind::Course(c)) if c == "web-development"));
        assert!(!matches("https://frontendmasters.com/courses/"));
        assert!(!matches("https://frontendmasters.com/teachers/"));
    }

    #[test]
    fn lessons() {
        let c: Value = serde_json::from_str(r#"{"lessonElements":["Introduction",0,1,"HTML",2],"lessonData":{"a2qogef6ba":{"slug":"tools","title":"Tools","index":1,"elementIndex":2,"hash":"a2qogef6ba","timestamp":"00:05:10 - 00:09:40"}}}"#).unwrap();
        let ch = chapters(&c);
        assert_eq!(ch, vec!["Introduction", "HTML"]);
        let e = lesson_entry("a2qogef6ba", &c["lessonData"]["a2qogef6ba"], &ch);
        assert_eq!(e.title.as_deref(), Some("Introduction - Tools"));
        assert_eq!(e.duration, Some(270.0));
        assert_eq!(e.url, "https://api.frontendmasters.com/v1/kabuki/video/a2qogef6ba");
    }
}
