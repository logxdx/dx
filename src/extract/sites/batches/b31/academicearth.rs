//! Academic Earth courses (`academicearth.org/playlists/<slug>/`): the lectures a course page lists. The old pages
//! had `<li class="lecture-preview">` links; today's (Next.js) pages link each lecture straight to its YouTube video.

use super::common::{clean_html, find_all, search};
use crate::extract::util::{html_unescape, meta, path_parts, url_join};
use crate::extract::{Entry, ExtractError, Extracted, Http, Playlist, Result};

fn course_id(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    let h = u.host_str()?.trim_start_matches("www.");
    if h != "academicearth.org" {
        return None;
    }
    match path_parts(url).as_slice() {
        [p, id, ..] if p == "playlists" => Some(id.clone()),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    course_id(url).is_some()
}

/// (link, title) of each lecture on a course page.
fn lectures(html: &str) -> Vec<(String, Option<String>)> {
    let old = find_all(html, r#"<li class="lecture-preview">\s*?<a target="_blank" href="([^"]+)">"#);
    if !old.is_empty() {
        return old.into_iter().map(|u| (u, None)).collect();
    }
    let re = regex::Regex::new(
        r#"<a\b[^>]*\bhref="((?:https?:)?//(?:www\.)?(?:youtube\.com/watch\?v=|youtu\.be/|vimeo\.com/)[^"]+)"[^>]*>(.*?)</a>"#,
    )
    .expect("valid regex");
    let mut out: Vec<(String, Option<String>)> = Vec::new();
    for c in re.captures_iter(html) {
        let u = html_unescape(&c[1]);
        if out.iter().any(|(x, _)| *x == u) {
            continue;
        }
        out.push((u, clean_html(&c[2])));
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = course_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page_url, html) = http.get_text(url, &[]).await?;
    let title = search(&html, &[r#"(?s)<h1 class="playlist-name"[^>]*?>(.*?)</h1>"#, r"(?s)<h1[^>]*>(.*?)</h1>"])
        .and_then(|t| clean_html(&t))
        .or_else(|| meta(&html, &["og:title"]))
        .unwrap_or_else(|| id.clone());
    let entries: Vec<Entry> =
        lectures(&html).into_iter().map(|(u, t)| Entry { url: url_join(&page_url, &u), title: t, ..Default::default() }).collect();
    if entries.is_empty() {
        return Err(ExtractError::unavailable("Academic Earth: no lectures on this course page"));
    }
    Ok(Extracted::Playlist(Playlist { id, title, extractor: "AcademicEarth:Course".into(), webpage_url: page_url, entries, ..Default::default() }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(course_id("http://academicearth.org/playlists/laws-of-nature/").as_deref(), Some("laws-of-nature"));
        assert!(!matches("https://academicearth.org/online-college-courses/"));
    }

    #[test]
    fn lecture_links() {
        let html = r#"<li class="x"><a class="y" href="http://www.youtube.com/watch?v=KTaIPz6oC9U" target="_blank" rel="noopener">Kepler&#x27;s Laws</a></li><li><a href="http://www.youtube.com/watch?v=KTaIPz6oC9U">dup</a></li>"#;
        let l = lectures(html);
        assert_eq!(l.len(), 1);
        assert_eq!(l[0].1.as_deref(), Some("Kepler's Laws"));
        let old = r#"<li class="lecture-preview"> <a target="_blank" href="/lectures/a">x</a>"#;
        assert_eq!(lectures(old)[0].0, "/lectures/a");
    }
}
