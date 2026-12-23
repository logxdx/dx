//! raywenderlich.com, now Kodeco (`raywenderlich.com/<course>/lessons/<n>`, `videos.raywenderlich.com/courses/...`,
//! the same paths on kodeco.com, and a course's lessons at `.../<course>`): a lesson plays a Vimeo video, handed to
//! dx's Vimeo extractor with the lesson page as referer, or read straight from the page's `og:video` file when it
//! names one (embed-only Vimeo videos refuse the public API). Subscriber-only lessons answer LOGIN_REQUIRED.

use super::common::{find_all, search};
use crate::extract::util::{html_unescape, jstr, meta, path_parts, smuggle_referer};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;

enum Kind {
    Lesson(String, String),
    Course(String),
}

fn kind(url: &str) -> Option<Kind> {
    let u = url::Url::parse(url).ok()?;
    let h = u.host_str()?.trim_start_matches("www.");
    let p = path_parts(url);
    let p: &[String] = match h {
        "raywenderlich.com" | "kodeco.com" => &p,
        "videos.raywenderlich.com" if p.first().map(String::as_str) == Some("courses") => &p[1..],
        _ => return None,
    };
    let course_like = |s: &str| s.split('-').next().is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()));
    match p {
        [c, l, n, ..] if l == "lessons" && !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()) => Some(Kind::Lesson(c.clone(), n.clone())),
        [c] if course_like(c) => Some(Kind::Course(c.clone())),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// The lesson's video id among a `data-collection` blob's contents (by ordinal).
fn collection_video(data: &Value, lesson: &str) -> Option<String> {
    let n: i64 = lesson.parse().ok()?;
    data["contents"].as_array()?.iter().find(|c| c["ordinal"].as_i64() == Some(n)).and_then(|c| c["identifier"].as_u64().map(|i| i.to_string()).or_else(|| jstr(c, &["identifier"])))
}

/// The Vimeo id a lesson page plays.
fn vimeo_id(html: &str) -> Option<String> {
    search(html, &[r#"data-vimeo-id=["'](\d+)"#]).or_else(|| {
        let source = search(html, &[r#"data-player-video-source-value=["']([^"']+)"#]);
        if source.as_deref().is_none_or(|s| s == "vimeo") {
            search(html, &[r#"data-player-video-id-value=["'](\d+)"#])
        } else {
            None
        }
    })
}

async fn lesson(http: &Http, url: &str, course: &str, n: &str) -> Result<Extracted> {
    let (page_url, html) = http.get_text(url, &[]).await?;
    if html.contains(">Subscribe to unlock") {
        return Err(ExtractError::login("Kodeco: this lesson is only available to subscribers (use --cookies)"));
    }
    // The page's own `og:video` is the lesson's Vimeo file (its embed-only videos refuse Vimeo's public API).
    if let Some(mp4) = meta(&html, &["og:video:secure_url", "og:video:url", "og:video"]).filter(|u| u.contains(".mp4")) {
        let title = meta(&html, &["og:title", "twitter:title"]).unwrap_or_else(|| format!("{course} {n}"));
        return Ok(Extracted::Video(Media {
            id: vimeo_id(&html).unwrap_or_else(|| format!("{course}/{n}")),
            title,
            extractor: "RayWenderlich".into(),
            webpage_url: page_url,
            description: meta(&html, &["og:description", "description"]),
            thumbnail: meta(&html, &["og:image", "twitter:image"]),
            formats: vec![Format::http("mp4", &mp4, "mp4")],
            ..Default::default()
        }));
    }
    let id = match vimeo_id(&html) {
        Some(id) => id,
        None => {
            let data: Value = search(&html, &[r#"data-collection=(?:"|')(\{.+?\})(?:"|')"#])
                .and_then(|d| serde_json::from_str(&html_unescape(&d)).ok())
                .unwrap_or(Value::Null);
            let thumb = meta(&html, &["og:image", "twitter:image"]).unwrap_or_default();
            let video = collection_video(&data, n)
                .or_else(|| search(&thumb, &[r"/videos/(\d+)/"]))
                .ok_or_else(|| ExtractError::unavailable(format!("Kodeco: no video for lesson {n} of {course}")))?;
            let csrf = meta(&html, &["csrf-token"]).unwrap_or_default();
            let mut headers = vec![("Referer", page_url.as_str()), ("X-Requested-With", "XMLHttpRequest")];
            if !csrf.is_empty() {
                headers.push(("X-CSRF-Token", csrf.as_str()));
            }
            let v = http.get_json(&format!("https://videos.raywenderlich.com/api/v1/videos/{video}.json"), &headers).await?;
            jstr(&v, &["video", "clips", "0", "provider_id"])
                .or_else(|| v["video"]["clips"][0]["provider_id"].as_u64().map(|i| i.to_string()))
                .ok_or_else(|| ExtractError::parse("Kodeco: no Vimeo id for this lesson"))?
        }
    };
    Ok(Extracted::Url { url: smuggle_referer(&format!("https://player.vimeo.com/video/{id}"), &page_url) })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Lesson(course, n) => lesson(http, url, &course, &n).await,
        Kind::Course(course) => {
            let (page_url, html) = http.get_text(url, &[]).await?;
            let base = url::Url::parse(&page_url).map(|u| format!("{}://{}", u.scheme(), u.host_str().unwrap_or("www.kodeco.com"))).unwrap_or_default();
            let entries: Vec<Entry> = find_all(&html, &format!(r#"<a[^>]+\bhref=["'](/{}/lessons/\d+)"#, regex::escape(&course)))
                .into_iter()
                .map(|p| Entry { url: format!("{base}{p}"), ..Default::default() })
                .collect();
            if entries.is_empty() {
                return Err(ExtractError::unavailable("Kodeco: no lessons on this course page"));
            }
            Ok(Extracted::Playlist(Playlist {
                title: meta(&html, &["og:title", "twitter:title"]).unwrap_or_else(|| course.clone()),
                id: course,
                extractor: "RayWenderlichCourse".into(),
                webpage_url: page_url,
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
        assert!(matches!(kind("https://www.raywenderlich.com/3530-testing-in-ios/lessons/1"), Some(Kind::Lesson(c, n)) if c == "3530-testing-in-ios" && n == "1"));
        assert!(matches!(kind("https://videos.raywenderlich.com/courses/105-testing-in-ios/lessons/1"), Some(Kind::Lesson(c, _)) if c == "105-testing-in-ios"));
        assert!(matches!(kind("https://www.raywenderlich.com/3530-testing-in-ios"), Some(Kind::Course(c)) if c == "3530-testing-in-ios"));
        assert!(matches!(kind("https://www.kodeco.com/3530-testing-in-ios/lessons/2"), Some(Kind::Lesson(..))));
        assert!(!matches("https://www.raywenderlich.com/about"));
        assert!(!matches("https://www.kodeco.com/"));
    }

    #[test]
    fn ids() {
        assert_eq!(vimeo_id(r#"<div data-player-video-id-value="248377018" data-player-video-source-value="vimeo">"#).as_deref(), Some("248377018"));
        assert_eq!(vimeo_id(r#"<div data-vimeo-id="1">"#).as_deref(), Some("1"));
        assert_eq!(vimeo_id(r#"<div data-player-video-id-value="2" data-player-video-source-value="youtube">"#), None);
        let d: Value = serde_json::from_str(r#"{"groups":[{}],"contents":[{"ordinal":1,"identifier":3018},{"ordinal":2,"identifier":3019}]}"#).unwrap();
        assert_eq!(collection_video(&d, "2").as_deref(), Some("3019"));
    }
}
