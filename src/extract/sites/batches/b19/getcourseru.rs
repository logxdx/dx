//! GetCourse schools (`<school>.getcourse.ru/<page>`, `.../pl/teach/control/lesson/view?id=<n>`, and the schools on
//! their own domains yt-dlp lists): the page's GetCourse players as a playlist; the player
//! (`player02.getcourse.ru/sign-player/?json=...`) as its HLS stream. Lessons behind a sign-in answer LOGIN_REQUIRED
//! unless `--cookies` carries a session.

use super::common::search;
use crate::extract::util::{html_title, html_unescape, jnum, json_after, jstr, meta, path_parts, query_param};
use crate::extract::{ExtractError, Extracted, Entry, Format, Http, Media, Playlist, Result};
use regex::Regex;

const DOMAINS: &[&str] = &["academymel.online", "marafon.mani-beauty.com", "on.psbook.ru"];
const LOGIN_PATH: &str = "/cms/system/login";

fn is_player(url: &str) -> bool {
    let Ok(u) = url::Url::parse(url) else { return false };
    matches!(u.scheme(), "http" | "https")
        && matches!(u.host_str(), Some("player02.getcourse.ru" | "cf-api-2.vhcdn.com"))
        && u.path().trim_end_matches('/') == "/sign-player"
        && u.query_pairs().any(|(k, v)| k == "json" && !v.is_empty())
}

/// The page id of a school page.
fn page_id(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    if !matches!(u.scheme(), "http" | "https") {
        return None;
    }
    let h = u.host_str()?;
    let school = h
        .strip_suffix(".getcourse.ru")
        .or_else(|| h.strip_suffix(".getcourse.io"))
        .is_some_and(|s| s != "player02" && !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'));
    if !(school || DOMAINS.contains(&h)) {
        return None;
    }
    let path = u.path();
    let lesson = path == "/teach/control/lesson/view" || path == "/pl/teach/control/lesson/view";
    if lesson {
        return query_param(url, "id").filter(|i| !i.is_empty() && i.chars().all(|c| c.is_ascii_digit()));
    }
    let rest = path.strip_prefix('/')?;
    if rest.is_empty() || rest.starts_with("pl/") || rest.starts_with("teach/") {
        return None;
    }
    Some(path_parts(url).join("/"))
}

pub fn matches(url: &str) -> bool {
    is_player(url) || page_id(url).is_some()
}

/// The GetCourse player links in a page.
fn players(html: &str) -> Vec<String> {
    let re = Regex::new(r#"<iframe[^>]+\bsrc=['"](https?://(?:player02\.getcourse\.ru|cf-api-2\.vhcdn\.com)/sign-player/?\?[^'"]*)"#).expect("valid regex");
    let mut out: Vec<String> = Vec::new();
    for c in re.captures_iter(html) {
        let u = html_unescape(&c[1]);
        if is_player(&u) && !out.contains(&u) {
            out.push(u);
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if is_player(url) {
        return player(http, url).await;
    }
    let display_id = page_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (final_url, html) = http.get_text(url, &[]).await?;
    if final_url.contains(LOGIN_PATH) {
        return Err(ExtractError::login("GetCourse: this lesson is only for the school's signed-in students (use --cookies)"));
    }
    let id = search(&html, &[r"window\.(?:lessonId|gcsObjectId)\s*=\s*(\d+)"]).unwrap_or_else(|| display_id.clone());
    let title = meta(&html, &["og:title"]).map(|t| html_unescape(&t)).or_else(|| html_title(&html));
    let entries: Vec<Entry> = players(&html).into_iter().map(|u| Entry { url: u, title: title.clone(), ..Default::default() }).collect();
    if entries.is_empty() {
        return Err(ExtractError::unavailable("GetCourse: no video on this page (it may need a signed-in student: --cookies)"));
    }
    Ok(Extracted::Playlist(Playlist {
        title: title.unwrap_or_else(|| display_id.clone()),
        id,
        extractor: "GetCourseRu".into(),
        webpage_url: final_url,
        entries,
        ..Default::default()
    }))
}

async fn player(http: &Http, url: &str) -> Result<Extracted> {
    let (_, html) = http.get_text(url, &[]).await?;
    let cfg = json_after(&html, "window.configs =")
        .or_else(|| json_after(&html, "window.configs="))
        .ok_or_else(|| ExtractError::unavailable("GetCourse: the player link has expired or is invalid"))?;
    let id = cfg.get("gcFileId").map(|v| v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string())).filter(|s| s != "null");
    let id = id.ok_or_else(|| ExtractError::parse("GetCourse: player without a file id"))?;
    let m3u8 = jstr(&cfg, &["masterPlaylistUrl"]).ok_or_else(|| ExtractError::unavailable("GetCourse: the player has no stream"))?;
    Ok(Extracted::Video(Media {
        title: jstr(&cfg, &["videoHash"]).unwrap_or_else(|| id.clone()),
        id,
        extractor: "GetCourseRuPlayer".into(),
        webpage_url: url.to_string(),
        duration: jnum(&cfg, &["videoDuration"]),
        formats: vec![Format::hls("hls", &m3u8)],
        http_headers: [("Referer".to_string(), url.to_string())].into_iter().collect(),
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert!(is_player("http://player02.getcourse.ru/sign-player/?json=eyJ2a&s=354ad&vh-static-feature=zigzag"));
        assert!(is_player("https://cf-api-2.vhcdn.com/sign-player/?json=example"));
        assert!(!is_player("https://player02.getcourse.ru/sign-player/?s=1"));
        assert_eq!(page_id("http://academymel.online/3video_1").as_deref(), Some("3video_1"));
        assert_eq!(page_id("https://academymel.getcourse.ru/3video_1").as_deref(), Some("3video_1"));
        assert_eq!(page_id("https://academymel.getcourse.ru/pl/teach/control/lesson/view?id=319141781&editMode=0").as_deref(), Some("319141781"));
        assert_eq!(page_id("https://gaismasmandalas.getcourse.io/ATLAUTSEVBUT").as_deref(), Some("ATLAUTSEVBUT"));
        assert!(page_id("https://player02.getcourse.ru/x").is_none());
        assert!(page_id("https://academymel.getcourse.ru/pl/cms/page").is_none());
        assert!(page_id("https://getcourse.ru/blog").is_none());
        let h = r#"<iframe class="vhi" src="https://player02.getcourse.ru/sign-player/?json=eyJ&amp;s=35&amp;vh=1" allow="x"></iframe>"#;
        assert_eq!(players(h), vec!["https://player02.getcourse.ru/sign-player/?json=eyJ&s=35&vh=1".to_string()]);
    }
}
