//! Alura (`cursos.alura.com.br/course/<course>/task/<id>`, and whole courses `.../course/<course>`): a task's HLS
//! video from the course player's JSON, a course as the playlist of its video tasks. Alura shows courses to signed-in
//! students only: without `--cookies` these answer LOGIN_REQUIRED.

use super::common::{find_all, search_html};
use crate::extract::util::{html_unescape, path_parts, url_join};
use crate::extract::{ExtractError, Extracted, Entry, Format, Http, Media, Playlist, Result};

const BASE: &str = "https://cursos.alura.com.br";

/// (course, task id) for a task; (course, None) for a course.
fn parse(url: &str) -> Option<(String, Option<String>)> {
    let u = url::Url::parse(url).ok()?;
    if !matches!(u.scheme(), "http" | "https") || !matches!(u.host_str(), Some("alura.com.br" | "cursos.alura.com.br")) {
        return None;
    }
    let p = path_parts(url);
    if p.first().map(String::as_str) != Some("course") {
        return None;
    }
    let course = p.get(1).filter(|c| !c.is_empty())?.clone();
    match (p.get(2).map(String::as_str), p.get(3)) {
        (Some("task"), Some(t)) => {
            let id: String = t.chars().take_while(char::is_ascii_digit).collect();
            if id.is_empty() {
                Some((course, None))
            } else {
                Some((course, Some(id)))
            }
        }
        _ => Some((course, None)),
    }
}

pub fn matches(url: &str) -> bool {
    parse(url).is_some()
}

fn is_login(final_url: &str) -> bool {
    final_url.contains("/login") || final_url.contains("loginForm")
}

fn login() -> ExtractError {
    ExtractError::login("Alura: courses are for signed-in students (use --cookies)")
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (course, task) = parse(url).ok_or_else(|| ExtractError::unsupported(url))?;
    match task {
        Some(id) => video(http, url, &course, &id).await,
        None => course_list(http, url, &course).await,
    }
}

async fn video(http: &Http, url: &str, course: &str, id: &str) -> Result<Extracted> {
    let api = format!("{BASE}/course/{course}/task/{id}/video");
    let (final_url, body) = match http.get_text(&api, &[("Accept", "application/json")]).await {
        Ok(r) => r,
        Err(e) if !http.has_cookies_for(BASE) && matches!(e.code, "NOT_FOUND" | "HTTP_FORBIDDEN") => return Err(login()),
        Err(e) => return Err(e),
    };
    if is_login(&final_url) {
        return Err(login());
    }
    let list: serde_json::Value = serde_json::from_str(&body).map_err(|_| {
        if http.has_cookies_for(BASE) {
            ExtractError::unavailable("Alura: this task has no video")
        } else {
            login()
        }
    })?;
    let mut formats = Vec::new();
    for (i, v) in list.as_array().into_iter().flatten().enumerate() {
        let Some(m3u8) = v.get("mp4").and_then(|x| x.as_str()) else { continue };
        let mut f = Format::hls(&format!("hls-{i}"), m3u8);
        // The playlist's name tells its quality (`...-hd.mp4...` is 720p, otherwise 480p).
        if let Some(res) = super::common::search(m3u8, &[r"-(\w*)\.mp4"]) {
            f.height = Some(if res == "hd" { 720 } else { 480 });
            f.format_id = format!("hls-{res}");
        }
        formats.push(f);
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Alura: this task has no video"));
    }
    let (_, page) = http.get_text(url, &[]).await?;
    let title = search_html(&page, &[r#"<span[^>]+class=["']task-body-header-title-text["'][^>]*>([^<]+)"#]).unwrap_or_else(|| id.to_string());
    Ok(Extracted::Video(Media { id: id.to_string(), title, extractor: "Alura".into(), webpage_url: url.to_string(), formats, ..Default::default() }))
}

async fn course_list(http: &Http, url: &str, course: &str) -> Result<Extracted> {
    let (final_url, html) = http.get_text(url, &[]).await?;
    if is_login(&final_url) {
        return Err(login());
    }
    let title = search_html(&html, &[r"(?s)<h1.*?>.*?<strong>(.*?)</strong></h[0-9]>"]).unwrap_or_else(|| course.to_string());
    let mut entries: Vec<Entry> = Vec::new();
    for section in find_all(&html, r#"<a\b[^>]*class="[^"]*\bcourseSectionList-section\b[^"]*"[^>]*href="([^"]*)""#)
        .into_iter()
        .chain(find_all(&html, r#"<a\b[^>]*href="([^"]*)"[^>]*class="[^"]*\bcourseSectionList-section\b"#))
    {
        let (_, page) = http.get_text(&url_join(&final_url, &html_unescape(&section)), &[]).await?;
        let links = find_all(&page, r#"<a\b[^>]*class="[^"]*\btask-menu-nav-item-link-VIDEO\b[^"]*"[^>]*href="([^"]*)""#)
            .into_iter()
            .chain(find_all(&page, r#"<a\b[^>]*href="([^"]*)"[^>]*class="[^"]*\btask-menu-nav-item-link-VIDEO\b"#));
        for l in links {
            let u = url_join(&final_url, &html_unescape(&l));
            if entries.iter().any(|e| e.url == u) {
                continue;
            }
            let id = parse(&u).and_then(|p| p.1);
            entries.push(Entry { url: u, id, ..Default::default() });
        }
    }
    if entries.is_empty() && !http.has_cookies_for(BASE) {
        return Err(login());
    }
    Ok(Extracted::Playlist(Playlist {
        id: course.to_string(),
        title,
        extractor: "AluraCourse".into(),
        webpage_url: final_url,
        entries,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(
            parse("https://cursos.alura.com.br/course/clojure-mutabilidade-com-atoms-e-refs/task/60095"),
            Some(("clojure-mutabilidade-com-atoms-e-refs".into(), Some("60095".into())))
        );
        assert_eq!(parse("https://cursos.alura.com.br/course/clojure-mutabilidade-com-atoms-e-refs"), Some(("clojure-mutabilidade-com-atoms-e-refs".into(), None)));
        assert!(parse("https://cursos.alura.com.br/courses").is_none());
        assert!(parse("https://www.alura.com.br/course/x").is_none());
        assert!(is_login("https://cursos.alura.com.br/app/login?urlAfterLogin=x"));
    }
}
