//! GameDev.tv course dashboards (`gamedev.tv/dashboard/courses/<course>[/<lecture>]`): a purchased course's lectures
//! (HLS each) through the student API, as a playlist, or one lecture. The API needs the student's sign-in, which dx
//! sends only as cookies (`--cookies`; dx has no site logins): without it, LOGIN_REQUIRED.

use super::common::{clean_html, media, rx};
use crate::extract::util::{date_from_unix, jstr, ju64, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;

fn ids(url: &str) -> Option<(String, Option<String>)> {
    let c = rx(r"^https?://(?:www\.)?gamedev\.tv/dashboard/courses/(\d+)(?:/(\d+))?").captures(url)?;
    Some((c[1].to_string(), c.get(2).map(|m| m.as_str().to_string())))
}

pub fn matches(url: &str) -> bool {
    ids(url).is_some()
}

/// Every lecture with a video: (lecture id, media).
fn lectures(data: &Value, course: &str, page: &str) -> Vec<(String, Media)> {
    let mut out = Vec::new();
    let course_title = jstr(data, &["title"]);
    let tags: Vec<String> = data["tags"].as_array().into_iter().flatten().filter_map(|t| jstr(t, &["name"])).collect();
    for s in data["sections"].as_array().into_iter().flatten() {
        let sid = jstr(s, &["id"]);
        for l in s["lectures"].as_array().into_iter().flatten() {
            let Some(pl) = jstr(l, &["video", "playListUrl"]).filter(|u| u.starts_with("http")) else { continue };
            let lid = jstr(l, &["id"]).unwrap_or_default();
            let display = [Some(course.to_string()), sid.clone(), Some(lid.clone())].into_iter().flatten().filter(|x| !x.is_empty()).collect::<Vec<_>>().join("-");
            let id = jstr(l, &["video", "guid"]).unwrap_or(display);
            let title = jstr(l, &["title"]).unwrap_or_else(|| id.clone());
            let mut m = media("GameDevTVDashboard", &id, &title, &format!("{page}/{lid}"));
            m.formats = vec![Format::hls("hls", &pl)];
            m.description = jstr(l, &["description"]).map(|d| clean_html(&d)).filter(|d| !d.is_empty());
            m.duration = ju64(l, &["video", "duration_in_sec"]).map(|d| d as f64);
            m.timestamp = jstr(l, &["video", "created_at"]).and_then(|t| unix_from_iso(&t));
            m.upload_date = m.timestamp.map(date_from_unix);
            m.playlist = course_title.clone();
            m.playlist_id = Some(course.to_string());
            m.tags = tags.clone();
            out.push((lid, m));
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (course, lecture) = ids(url).ok_or_else(|| ExtractError::unsupported(url))?;
    if !http.has_cookies_for("https://api.gamedev.tv/") && !http.has_cookies_for("https://www.gamedev.tv/") {
        return Err(ExtractError::login("GameDev.tv: this content is only available with purchase (sign in, then use --cookies)"));
    }
    let d = http.get_json(&format!("https://api.gamedev.tv/api/courses/my/{course}"), &[("Accept", "application/json")]).await.map_err(|e| match e.code {
        "HTTP_FORBIDDEN" | "NOT_FOUND" => ExtractError::login("GameDev.tv: the course API refused this sign-in (the course must be purchased)"),
        _ => e,
    })?;
    let data = &d["data"];
    let page = format!("https://www.gamedev.tv/dashboard/courses/{course}");
    let mut all = lectures(data, &course, &page);
    if let Some(l) = lecture {
        let pos = all.iter().position(|(id, _)| *id == l).ok_or_else(|| ExtractError::unavailable("GameDev.tv: lecture not found"))?;
        let (_, mut m) = all.swap_remove(pos);
        m.webpage_url = url.to_string();
        return Ok(Extracted::Video(m));
    }
    let entries = all
        .into_iter()
        .map(|(lid, m)| Entry { url: format!("{page}/{lid}"), id: Some(m.id), title: Some(m.title), duration: m.duration, uploader: None })
        .collect();
    Ok(Extracted::Playlist(Playlist {
        id: course.clone(),
        title: jstr(data, &["title"]).unwrap_or(course),
        extractor: "GameDevTVDashboard".into(),
        webpage_url: url.into(),
        uploader: None,
        entries,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls_and_lectures() {
        assert_eq!(ids("https://www.gamedev.tv/dashboard/courses/25"), Some(("25".into(), None)));
        assert_eq!(ids("https://www.gamedev.tv/dashboard/courses/63/2279"), Some(("63".into(), Some("2279".into()))));
        assert!(ids("https://www.gamedev.tv/courses/x").is_none());
        let d = json!({"title": "C", "sections": [{"id": 219, "lectures": [
            {"id": 2279, "title": "Intro", "video": {"playListUrl": "https://v/x.m3u8", "guid": "df04", "duration_in_sec": 1405}},
            {"id": 2280, "title": "Text only"}]}]});
        let l = lectures(&d, "63", "https://www.gamedev.tv/dashboard/courses/63");
        assert_eq!(l.len(), 1);
        assert_eq!(l[0].0, "2279");
        assert_eq!(l[0].1.id, "df04");
        assert_eq!(l[0].1.duration, Some(1405.0));
    }
}
