//! Treehouse (`teamtreehouse.com/library/<course>[/<step>]`): a video step (the page's HTML5 player, a 30-second
//! preview without a subscriber's `--cookies`), or a course / workshop as a playlist of its video steps (the course's
//! stages list, `<course>/stages`).

use super::common::{attributes, clean_html, html5_media, re};
use crate::extract::util::{html_unescape, meta, parse_duration, path_parts, url_join};
use crate::extract::{ExtractError, Entry, Extracted, Http, Media, Playlist, Result};
use std::sync::OnceLock;

fn display_id(url: &str) -> Option<String> {
    let h = crate::extract::util::host(url);
    if h != "teamtreehouse.com" {
        return None;
    }
    let p = path_parts(url);
    match p.as_slice() {
        [lib, rest @ ..] if lib == "library" && !rest.is_empty() && !rest[0].contains(':') => Some(rest.last()?.clone()),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    display_id(url).is_some()
}

/// The video steps of a stages list or workshop list: (link, title, duration).
fn video_steps(base: &str, html: &str) -> Vec<Entry> {
    static A: OnceLock<regex::Regex> = OnceLock::new();
    static H4: OnceLock<regex::Regex> = OnceLock::new();
    static P: OnceLock<regex::Regex> = OnceLock::new();
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for c in re(&A, r"(?s)(<a\b[^>]*>)(.*?)</a>").captures_iter(html) {
        let a = attributes(&c[1]);
        let Some(href) = a.get("href").filter(|h| h.starts_with("/library/")) else { continue };
        let inner = &c[2];
        // Steps are marked by their icon; quizzes and code challenges aren't videos.
        if !(inner.contains("video-22-icon") || inner.contains("video-icon")) {
            continue;
        }
        let u = url_join(base, href);
        if !seen.insert(u.clone()) {
            continue;
        }
        let title = re(&H4, r"(?s)<h4[^>]*>(.*?)</h4>").captures(inner).map(|t| clean_html(&t[1])).filter(|t| !t.is_empty());
        let duration = re(&P, r"(?s)<p[^>]*>\s*(\d+:\d+(?::\d+)?)\s*</p>").captures(inner).and_then(|d| parse_duration(&d[1]));
        out.push(Entry { id: u.rsplit('/').next().map(str::to_string), url: u, title, duration, ..Default::default() });
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = display_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (final_url, page) = http.get_text(url, &[]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("Treehouse: no such course or step"),
        _ => e,
    })?;
    let title = meta(&page, &["og:title", "twitter:title"]).map(|t| html_unescape(&t));
    let description = meta(&page, &["description", "og:description", "twitter:description"]).map(|t| html_unescape(&t));
    if let Some((formats, mut subtitles, poster)) = html5_media(&final_url, &page) {
        for s in subtitles.values_mut().flatten() {
            if s.url.contains("/captions") {
                s.ext = "srt".into();
            }
        }
        let preview = page.contains(r#"data-preview="true""#);
        let duration = if preview {
            Some(30.0)
        } else {
            static D: OnceLock<regex::Regex> = OnceLock::new();
            re(&D, r#"data-duration="(\d+)""#).captures(&page).and_then(|c| c[1].parse::<f64>().ok()).map(|ms| ms / 1000.0)
        };
        let mut formats = formats;
        if preview {
            // Only subscribers (`--cookies`) get the whole video.
            for f in &mut formats {
                f.format_note = Some("30-second preview".into());
            }
        }
        let id = path_parts(&final_url).last().cloned().unwrap_or(id);
        return Ok(Extracted::Video(Media {
            title: title.unwrap_or_else(|| id.clone()),
            id,
            extractor: "TeamTreeHouse".into(),
            webpage_url: final_url,
            description,
            duration,
            thumbnail: poster,
            formats,
            subtitles,
            ..Default::default()
        }));
    }
    static WORKSHOP: OnceLock<regex::Regex> = OnceLock::new();
    static STAGES: OnceLock<regex::Regex> = OnceLock::new();
    let mut title = title;
    let entries = if let Some(w) = re(&WORKSHOP, r#"(?s)<ul[^>]+id="workshop-videos"[^>]*>(.+?)</ul>"#).captures(&page) {
        let mut e = video_steps(&final_url, &w[1]);
        if e.is_empty() {
            // Workshop lists carry no icons: every link is a video.
            static A: OnceLock<regex::Regex> = OnceLock::new();
            e = re(&A, r#"<a[^>]+href="([^"]+)""#)
                .captures_iter(&w[1])
                .map(|c| {
                    let u = url_join(&final_url, &html_unescape(&c[1]));
                    Entry { id: u.rsplit('/').next().map(str::to_string), url: u, ..Default::default() }
                })
                .collect();
        }
        e
    } else if let Some(s) = re(&STAGES, r#"(?s)<div[^>]+id="syllabus-stages"[^>]+data-url="([^"]+)""#).captures(&page) {
        let (_, stages) = http.get_text(&url_join(&final_url, &html_unescape(&s[1])), &[]).await?;
        title = title.map(|t| t.trim_end_matches(" Course").to_string());
        video_steps(&final_url, &stages)
    } else {
        return Err(ExtractError::unavailable("Treehouse: this page has no video"));
    };
    Ok(Extracted::Playlist(Playlist {
        title: title.unwrap_or_else(|| id.clone()),
        id,
        extractor: "TeamTreeHouse".into(),
        webpage_url: final_url,
        uploader: None,
        entries,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(display_id("https://teamtreehouse.com/library/introduction-to-user-authentication-in-php").as_deref(), Some("introduction-to-user-authentication-in-php"));
        assert_eq!(display_id("https://teamtreehouse.com/library/deploying-a-react-app").as_deref(), Some("deploying-a-react-app"));
        assert_eq!(display_id("https://teamtreehouse.com/library/course-x/application-overview").as_deref(), Some("application-overview"));
        assert!(display_id("https://teamtreehouse.com/library/topic:php").is_none());
        assert!(display_id("https://teamtreehouse.com/library").is_none());
    }

    #[test]
    fn stages() {
        let h = r#"<h2 id="a">Stage</h2><ul><li><a class="x" href="/library/c/intro"><svg class="instruction-icon"></svg><h4>Intro</h4><p></p></a></li>
<li><a class="x" href="/library/c/auth"><svg class="video-22-icon"></svg><h4>Authentication vs Authorization</h4><p>1:46</p></a></li>
<li><a class="x" href="/library/c/a/quiz"><svg class="quiz-22-icon"></svg><h4>Quiz</h4><p>5 questions</p></a></li></ul>"#;
        let e = video_steps("https://teamtreehouse.com/library/c", h);
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].url, "https://teamtreehouse.com/library/c/auth");
        assert_eq!(e[0].title.as_deref(), Some("Authentication vs Authorization"));
        assert_eq!(e[0].duration, Some(106.0));
    }
}
