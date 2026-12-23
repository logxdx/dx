//! Teachable schools: a course's curriculum (`<school>/courses/[enrolled/]<course>`, `<school>/p/<course>`) as a list
//! of its video lectures, and a lecture (`<school>/courses/<course>/lectures/<id>`), whose Wistia players go to dx's
//! Wistia extractor. The notable schools yt-dlp knows are claimed by host; any other Teachable school works with the
//! `teachable:` prefix (`teachable:https://<school>/p/<course>`). Locked lectures need `--cookies` from a signed-in
//! browser (LOGIN_REQUIRED).

use super::common::{clean_html, re, search, search_html};
use crate::extract::util::url_join;
use crate::extract::{Entry, ExtractError, Extracted, Http, Playlist, Result};
use std::sync::OnceLock;

const PREFIX: &str = "teachable:";
const SITES: &str = r"v1\.upskillcourses\.com|gns3\.teachable\.com|academyhacker\.com|stackskills\.com|market\.saleshacker\.com|learnability\.org|edurila\.com|courses\.workitdaily\.com";

#[derive(Debug, PartialEq)]
enum Kind {
    /// (site, course id)
    Course(String, String),
    /// (site, lecture id)
    Lecture(String, String),
}

fn kind(url: &str) -> Option<Kind> {
    static LECTURE: OnceLock<regex::Regex> = OnceLock::new();
    static COURSE: OnceLock<regex::Regex> = OnceLock::new();
    let head = format!(r"^(?:{PREFIX}https?://([a-zA-Z0-9.-]+)|https?://(?:www\.)?({SITES}))");
    let site = |c: &regex::Captures| c.get(1).or(c.get(2)).map(|m| m.as_str().to_string()).unwrap_or_default();
    if let Some(c) = re(&LECTURE, &format!(r"{head}/courses/[^/]+/lectures/(\d+)")).captures(url) {
        return Some(Kind::Lecture(site(&c), c[3].to_string()));
    }
    re(&COURSE, &format!(r"{head}/(?:courses|p)/(?:enrolled/)?([^/?#&]+)")).captures(url).map(|c| Kind::Course(site(&c), c[3].to_string()))
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// The lectures of a course page that hold a video (a YouTube-play icon or a duration), as entries.
fn course_entries(html: &str, site: &str, prefixed: bool) -> Vec<Entry> {
    static LI: OnceLock<regex::Regex> = OnceLock::new();
    static DUR: OnceLock<regex::Regex> = OnceLock::new();
    let mut out = Vec::new();
    for m in re(&LI, r#"(?s)<li[^>]+class=(?:"[^"]*?section-item[^>]+>|'[^']*?section-item[^>]+>).+?</li>"#).find_iter(html) {
        let li = m.as_str();
        if !li.contains("fa-youtube-play") && !re(&DUR, r"\d{1,2}:\d{2}").is_match(li) {
            continue;
        }
        let Some(href) = search(li, &[r#"<a[^>]+href="([^"]+)""#, r#"<a[^>]+href='([^']+)'"#]) else { continue };
        let mut link = url_join(&format!("https://{site}/"), &href);
        if prefixed {
            link = format!("{PREFIX}{link}");
        }
        out.push(Entry {
            url: link,
            id: search(&href, &[r"/lectures/(\d+)"]),
            title: search_html(li, &[r#"<span[^>]+class=["']lecture-name[^>]+>([^<]+)"#]).map(|t| t.split_whitespace().collect::<Vec<_>>().join(" ")),
            ..Default::default()
        });
    }
    out
}

/// The Wistia media ids a lecture page embeds.
fn wistia_ids(html: &str) -> Vec<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let mut ids: Vec<String> = Vec::new();
    for c in re(
        &RE,
        r#"(?:wistia\.(?:net|com)/(?:embed/)?(?:iframe|medias)/|wistia_async_|data-wistia-id=["']|Wistia\.embed\(["'])([a-z0-9]{10})\b"#,
    )
    .captures_iter(html)
    {
        if !ids.contains(&c[1].to_string()) {
            ids.push(c[1].to_string());
        }
    }
    ids
}

fn is_locked(html: &str) -> bool {
    [
        r#"class=["']lecture-contents-locked"#,
        r">\s*Lecture contents locked",
        r#"id=["']lecture-locked"#,
        r#"class=["'](?:inner-)?lesson-locked"#,
        r">LESSON LOCKED<",
    ]
    .iter()
    .any(|p| regex::Regex::new(p).is_ok_and(|r| r.is_match(html)))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let k = kind(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let prefixed = url.starts_with(PREFIX);
    let page = url.strip_prefix(PREFIX).unwrap_or(url);
    let (_, html) = http.get_text(page, &[]).await?;
    match k {
        Kind::Course(site, id) => {
            let title = search_html(
                &html,
                &[r#"(?s)<img[^>]+class=["']course-image[^>]+>\s*<h\d>(.+?)</h"#, r#"(?s)<h\d[^>]+class=["']course-title[^>]+>(.+?)</h"#],
            )
            .or_else(|| crate::extract::util::meta(&html, &["og:title"]));
            Ok(Extracted::Playlist(Playlist {
                title: title.unwrap_or_else(|| id.clone()),
                entries: course_entries(&html, &site, prefixed),
                id,
                extractor: "TeachableCourse".into(),
                webpage_url: page.to_string(),
                uploader: None,
            }))
        }
        Kind::Lecture(_, id) => {
            let ids = wistia_ids(&html);
            if ids.is_empty() {
                if is_locked(&html) {
                    return Err(ExtractError::login("Teachable: lecture contents locked; pass --cookies from a signed-in browser"));
                }
                return Err(ExtractError::unavailable("Teachable: no video in this lecture"));
            }
            if ids.len() == 1 {
                return Ok(Extracted::Url { url: format!("https://fast.wistia.net/embed/iframe/{}", ids[0]) });
            }
            let title = crate::extract::util::meta(&html, &["og:title"]).map(|t| clean_html(&t));
            Ok(Extracted::Playlist(Playlist {
                title: title.unwrap_or_else(|| id.clone()),
                id,
                extractor: "Teachable".into(),
                webpage_url: page.to_string(),
                uploader: None,
                entries: ids.into_iter().map(|w| Entry { url: format!("https://fast.wistia.net/embed/iframe/{w}"), id: Some(w), ..Default::default() }).collect(),
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        let c = |s: &str, id: &str| Some(Kind::Course(s.into(), id.into()));
        assert_eq!(kind("http://v1.upskillcourses.com/courses/essential-web-developer-course/"), c("v1.upskillcourses.com", "essential-web-developer-course"));
        assert_eq!(kind("http://v1.upskillcourses.com/courses/enrolled/119763"), c("v1.upskillcourses.com", "119763"));
        assert_eq!(kind("https://gns3.teachable.com/courses/enrolled/423415"), c("gns3.teachable.com", "423415"));
        assert_eq!(kind("teachable:https://learn.vrdev.school/p/gear-vr-developer-mini"), c("learn.vrdev.school", "gear-vr-developer-mini"));
        assert_eq!(
            kind("https://gns3.teachable.com/courses/gns3-certified-associate/lectures/6842364"),
            Some(Kind::Lecture("gns3.teachable.com".into(), "6842364".into()))
        );
        assert!(!matches("https://learn.vrdev.school/p/gear-vr-developer-mini"));
    }

    #[test]
    fn parse() {
        let html = r#"<li class='section-item clearfix'><a class='item' href='/courses/x/lectures/1'><span class='lecture-name'>
   Intro
   - 2:05 </span></a></li>
            <li class="section-item"><a href="/courses/x/lectures/2"><span class="lecture-name">Text only</span></a></li>
            <li class="section-item completed"><a href="/courses/x/lectures/3"><i class="fa fa-youtube-play"></i><span class="lecture-name">Video</span></a></li>"#;
        let e = course_entries(html, "stackskills.com", false);
        assert_eq!(e.len(), 2);
        assert_eq!(e[0].url, "https://stackskills.com/courses/x/lectures/1");
        assert_eq!(e[0].title.as_deref(), Some("Intro - 2:05"));
        assert_eq!(e[1].id.as_deref(), Some("3"));
        assert_eq!(course_entries(html, "s.com", true)[0].url, "teachable:https://s.com/courses/x/lectures/1");
        assert_eq!(wistia_ids(r#"<div class="wistia_embed wistia_async_untlgzk1v7"></div><iframe src="//fast.wistia.net/embed/iframe/untlgzk1v7">"#), vec!["untlgzk1v7"]);
        assert!(is_locked("<div class='lecture-contents-locked'>"));
    }
}
