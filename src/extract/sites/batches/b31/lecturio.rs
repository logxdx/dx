//! Lecturio (`app.lecturio.com/<portal>/<slug>.lecture`, `app.lecturio.com/#/lecture/c/<course>/<id>`,
//! `lecturio.de/.../<slug>.vortrag`, courses at `app.lecturio.com/<portal>/<slug>.course`, `#/course/c/<id>` and
//! `lecturio.de/<area>/<slug>.kurs`): the HTML5 player API gives each lecture's files (HLS, DASH, MP4 per quality) and
//! captions. Free lectures play without an account; others need a signed-in `--cookies` session.

use super::common::{clean_html, search};
use crate::extract::util::{html_unescape, jstr, path_parts, url_ext, url_join};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;

const API: &str = "https://app.lecturio.com/api/en/latest/html5/";

#[derive(Debug, PartialEq)]
enum Kind {
    /// (slug, lecture id)
    Lecture(Option<String>, Option<String>),
    /// (slug, course id)
    Course(Option<String>, Option<String>),
    DeCourse(String),
}

fn kind(url: &str) -> Option<Kind> {
    let u = url::Url::parse(url).ok()?;
    let h = u.host_str()?;
    let p = path_parts(url);
    let frag = u.fragment().unwrap_or("");
    let digits = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
    if h == "app.lecturio.com" {
        // `#/lecture/c/<course>/<id>` / `#/course/c/<id>` (or the same as a path).
        let route: Vec<&str> = if frag.starts_with('/') && p.is_empty() {
            frag.split('/').filter(|s| !s.is_empty()).collect()
        } else {
            p.iter().map(String::as_str).collect()
        };
        match route.as_slice() {
            ["lecture", "c", _, id, ..] if digits(id) => return Some(Kind::Lecture(None, Some(id.to_string()))),
            ["course", "c", id, ..] if digits(id) => return Some(Kind::Course(None, Some(id.to_string()))),
            _ => {}
        }
        if u.scheme() != "https" && p.len() == 2 && p[1].ends_with(".lecture") {
            return None;
        }
        if let [_, page] = p.as_slice() {
            if let Some(s) = page.strip_suffix(".lecture").filter(|s| !s.is_empty()) {
                return Some(Kind::Lecture(Some(s.to_string()), None));
            }
            if let Some(s) = page.strip_suffix(".course").filter(|s| !s.is_empty()) {
                return Some(Kind::Course(Some(s.to_string()), None));
            }
        }
        return None;
    }
    if h == "lecturio.de" || h == "www.lecturio.de" {
        let last = p.last()?;
        if let Some(s) = last.strip_suffix(".vortrag").filter(|s| !s.is_empty() && p.len() >= 2) {
            return (u.scheme() == "https").then(|| Kind::Lecture(Some(s.to_string()), None));
        }
        if let Some(s) = last.strip_suffix(".kurs").filter(|s| !s.is_empty() && p.len() == 2) {
            return Some(Kind::DeCourse(s.to_string()));
        }
    }
    None
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn cc_lang(name: &str) -> String {
    match name {
        "Arabic" => "ar",
        "Bulgarian" => "bg",
        "German" => "de",
        "English" => "en",
        "Spanish" => "es",
        "Persian" => "fa",
        "French" => "fr",
        "Japanese" => "ja",
        "Polish" => "pl",
        "Pashto" => "ps",
        "Russian" => "ru",
        other => other,
    }
    .to_string()
}

fn lecture_media(v: &Value, slug: Option<&str>, id: Option<&str>, url: &str) -> Result<Media> {
    let title = jstr(v, &["title"]).map(|t| t.trim().to_string()).ok_or_else(|| ExtractError::unavailable("Lecturio: this lecture does not exist"))?;
    let id = id.map(str::to_string).or_else(|| {
        let pid = jstr(v, &["productId"]).or_else(|| jstr(v, &["uid"]))?;
        let parts: Vec<&str> = pid.split('_').collect();
        (parts.len() == 2).then(|| parts[1].to_string())
    });
    let label_re = Regex::new(r"^(\d+)p\s*\(([^)]+)\)").expect("valid regex");
    let mut formats = Vec::new();
    for f in v["content"]["media"].as_array().into_iter().flatten() {
        let Some(file) = jstr(f, &["file"]).filter(|u| u.starts_with("http")) else { continue };
        let ext = url_ext(&file).unwrap_or_default();
        let label = jstr(f, &["label"]);
        let n = formats.len();
        match ext.as_str() {
            "smil" => continue,
            "m3u8" => formats.push(Format::hls(&format!("hls-{n}"), &file)),
            "mpd" => formats.push(Format::dash(&format!("dash-{n}"), &file)),
            _ => {
                let mut x = Format::http(label.as_deref().unwrap_or("mp4"), &file, if ext.is_empty() { "mp4" } else { &ext });
                x.filesize = f["fileSize"].as_u64().filter(|s| *s > 0).map(|s| s * 1000);
                if let Some(c) = label.as_deref().and_then(|l| label_re.captures(l)) {
                    x.format_id = c[2].to_string();
                    x.height = c[1].parse().ok();
                }
                formats.push(x);
            }
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::login("Lecturio: no video files for this lecture; it may need a signed-in account (use --cookies)"));
    }
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    let mut automatic: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for cc in v["captions"].as_array().into_iter().flatten() {
        let Some(cu) = jstr(cc, &["url"]) else { continue };
        let label = jstr(cc, &["translatedCode"]).unwrap_or_default();
        let lang = jstr(cc, &["languageCode"])
            .or_else(|| search(&cu, &[r"/([a-z]{2})_"]))
            .unwrap_or_else(|| label.split_whitespace().next().unwrap_or("en").to_string());
        let original = search(&cu, &[r"/[a-z]{2}_([a-z]{2})_"]);
        let target = if label.contains("auto-translated") || original.is_some() { &mut automatic } else { &mut subtitles };
        target.entry(cc_lang(&lang)).or_default().push(Subtitle { url: cu, ext: "vtt".into(), name: None });
    }
    Ok(Media {
        id: id.or_else(|| slug.map(str::to_string)).unwrap_or_default(),
        title,
        extractor: "Lecturio".into(),
        webpage_url: url.to_string(),
        formats,
        subtitles,
        automatic_captions: automatic,
        ..Default::default()
    })
}

fn de_course_entries(html: &str, url: &str) -> Vec<Entry> {
    let re = Regex::new(r#"(?s)<td[^>]+\bdata-lecture-id=["'](\d+).+?\bhref=["']([^"']+\.vortrag)\b[^>]*>"#).expect("valid regex");
    re.captures_iter(html).map(|c| Entry { url: url_join(url, &c[2]), id: Some(c[1].to_string()), ..Default::default() }).collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Lecture(slug, id) => {
            let path = match (&id, &slug) {
                (Some(i), _) => format!("lectures/{i}"),
                (None, Some(s)) => format!("lecture/{s}.json"),
                _ => return Err(ExtractError::unsupported(url)),
            };
            let v = http.get_json(&format!("{API}{path}"), &[]).await?;
            Ok(Extracted::Video(lecture_media(&v, slug.as_deref(), id.as_deref(), url)?))
        }
        Kind::Course(slug, id) => {
            let path = match (&id, &slug) {
                (Some(i), _) => format!("courses/{i}"),
                (None, Some(s)) => format!("course/content/{s}.json"),
                _ => return Err(ExtractError::unsupported(url)),
            };
            let v = http.get_json(&format!("{API}{path}"), &[]).await?;
            let course_id = id.clone().or_else(|| jstr(&v, &["uid"]).and_then(|u| u.strip_prefix("c_").map(str::to_string)));
            let entries: Vec<Entry> = v["lectures"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|l| {
                    let lid = l["id"].as_u64().map(|n| n.to_string()).or_else(|| jstr(l, &["id"]));
                    let link = match jstr(l, &["url"]) {
                        Some(u) => url_join(url, &u),
                        None => format!("https://app.lecturio.com/#/lecture/c/{}/{}", course_id.clone()?, lid.clone()?),
                    };
                    Some(Entry { url: link, id: lid, title: jstr(l, &["title"]), ..Default::default() })
                })
                .collect();
            let display = slug.or(id).unwrap_or_default();
            Ok(Extracted::Playlist(Playlist {
                title: jstr(&v, &["title"]).unwrap_or_else(|| display.clone()),
                id: display,
                extractor: "LecturioCourse".into(),
                webpage_url: url.to_string(),
                entries,
                ..Default::default()
            }))
        }
        Kind::DeCourse(slug) => {
            let (page_url, html) = http.get_text(url, &[]).await?;
            let entries = de_course_entries(&html, &page_url);
            if entries.is_empty() {
                return Err(ExtractError::unavailable("Lecturio: no lectures on this course page"));
            }
            let title = search(&html, &[r"<h1[^>]*>([^<]+)"]).map(|t| html_unescape(t.trim())).and_then(|t| clean_html(&t)).unwrap_or_else(|| slug.clone());
            Ok(Extracted::Playlist(Playlist { id: slug, title, extractor: "LecturioDeCourse".into(), webpage_url: page_url, entries, ..Default::default() }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(
            kind("https://app.lecturio.com/medical-courses/important-concepts-and-terms-introduction-to-microbiology.lecture#tab/videos"),
            Some(Kind::Lecture(Some("important-concepts-and-terms-introduction-to-microbiology".into()), None))
        );
        assert_eq!(kind("https://app.lecturio.com/#/lecture/c/6434/39634"), Some(Kind::Lecture(None, Some("39634".into()))));
        assert_eq!(kind("https://www.lecturio.de/jura/oeffentliches-recht-staatsexamen.vortrag"), Some(Kind::Lecture(Some("oeffentliches-recht-staatsexamen".into()), None)));
        assert_eq!(
            kind("https://www.lecturio.de/jura/oeffentliches-recht-at-1-staatsexamen/oeffentliches-recht-staatsexamen.vortrag"),
            Some(Kind::Lecture(Some("oeffentliches-recht-staatsexamen".into()), None))
        );
        assert_eq!(kind("https://app.lecturio.com/medical-courses/microbiology-introduction.course#/"), Some(Kind::Course(Some("microbiology-introduction".into()), None)));
        assert_eq!(kind("https://app.lecturio.com/#/course/c/6434"), Some(Kind::Course(None, Some("6434".into()))));
        assert_eq!(kind("https://www.lecturio.de/jura/grundrechte.kurs"), Some(Kind::DeCourse("grundrechte".into())));
        assert!(!matches("https://app.lecturio.com/"));
    }

    #[test]
    fn lecture() {
        let v: Value = serde_json::from_str(r#"{"uid":"l_39634","productId":"L_39634","title":" Important ","content":{"media":[{"label":"HLS","file":"https://c/x/manifest/video.m3u8"},{"label":"1080p (HD)","file":"https://vod/a.mp4","fileSize":1200},{"file":"https://x/a.smil"}]},"captions":[{"languageCode":"ar","translatedCode":"Arabic (auto-translated)","url":"https://d/ar_39634_b.vtt"},{"translatedCode":"English","url":"https://d/en_39634_b.vtt"}]}"#).unwrap();
        let m = lecture_media(&v, Some("s"), None, "u").unwrap();
        assert_eq!(m.id, "39634");
        assert_eq!(m.title, "Important");
        assert_eq!(m.formats.len(), 2);
        assert_eq!(m.formats[1].format_id, "HD");
        assert_eq!(m.formats[1].height, Some(1080));
        assert!(m.automatic_captions.contains_key("ar"));
        assert!(m.subtitles.contains_key("en"));
    }
}
