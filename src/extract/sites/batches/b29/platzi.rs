//! Platzi: a class (`platzi.com/clases/<course>/<id>-<slug>/`, `courses.platzi.com/classes/<course>/<id>-<slug>/`) from
//! the page's `client_data` (its servers' HLS and DASH manifests), and a course (`platzi.com/clases/<course>/`) as a
//! playlist of its video classes (the page's `initialProps.concepts`). Classes are for members: without `--cookies`
//! from a signed-in account they answer LOGIN_REQUIRED.

use super::common::re;
use crate::extract::util::{base64_decode, json_after_re, jnum, jstr, url_join};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;
use std::sync::OnceLock;

#[derive(Debug, PartialEq)]
enum Page {
    Class(String),
    Course(String),
}

fn page(url: &str) -> Option<Page> {
    static CLASS: OnceLock<regex::Regex> = OnceLock::new();
    static COURSE: OnceLock<regex::Regex> = OnceLock::new();
    if let Some(c) = re(&CLASS, r"^https?://(?:platzi\.com/clases|courses\.platzi\.com/classes)/[^/]+/(\d+)-[^/?#&]+").captures(url) {
        return Some(Page::Class(c[1].to_string()));
    }
    re(&COURSE, r"^https?://(?:platzi\.com/clases|courses\.platzi\.com/classes)/([^/?#&]+)").captures(url).map(|c| Page::Course(c[1].to_string()))
}

pub fn matches(url: &str) -> bool {
    page(url).is_some()
}

fn class_media(data: &Value, id: &str, url: &str) -> Result<Media> {
    let material = &data["initialState"]["material"];
    let desc = &material["description"];
    let mut formats = Vec::new();
    for (server, s) in material["videos"].as_object().into_iter().flatten() {
        if let Some(u) = jstr(s, &["hls"]).filter(|u| u.starts_with("http")) {
            formats.push(Format::hls(&format!("hls-{server}"), &u));
        }
        if let Some(u) = jstr(s, &["dash"]).filter(|u| u.starts_with("http")) {
            formats.push(Format::dash(&format!("dash-{server}"), &u));
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::login("Platzi: this class is for members; pass --cookies from a signed-in account"));
    }
    let description = jstr(desc, &["content"])
        .and_then(|c| base64_decode(&c))
        .and_then(|b| String::from_utf8(b).ok())
        .map(|h| super::common::clean_html(&h))
        .filter(|d| !d.is_empty());
    Ok(Media {
        id: id.to_string(),
        title: jstr(desc, &["title"]).unwrap_or_else(|| id.to_string()),
        extractor: "Platzi".into(),
        webpage_url: url.to_string(),
        description,
        duration: jnum(material, &["duration"]).map(|m| m * 60.0),
        formats,
        ..Default::default()
    })
}

fn course_entries(props: &Value, url: &str) -> Vec<Entry> {
    let mut out = Vec::new();
    for chapter in props["concepts"].as_array().into_iter().flatten() {
        for m in chapter["materials"].as_array().into_iter().flatten() {
            if jstr(m, &["material_type"]).as_deref() != Some("video") {
                continue;
            }
            let Some(u) = jstr(m, &["url"]) else { continue };
            out.push(Entry { url: url_join(url, &u), id: jstr(m, &["id"]), title: jstr(m, &["name"]), ..Default::default() });
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let p = page(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (final_url, html) = http.get_text(url, &[]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("Platzi: no such class or course (Platzi moved its courses to /cursos/)"),
        _ => e,
    })?;
    let signed_out = final_url.contains("/login") || !http.has_cookies_for(url);
    match p {
        Page::Class(id) => {
            static CD: OnceLock<regex::Regex> = OnceLock::new();
            let Some(data) = json_after_re(&html, re(&CD, r"client_data\s*=\s*")) else {
                return Err(if signed_out {
                    ExtractError::login("Platzi: classes are for members; pass --cookies from a signed-in account")
                } else {
                    ExtractError::parse("Platzi: no class data in the page")
                });
            };
            Ok(Extracted::Video(class_media(&data, &id, url)?))
        }
        Page::Course(name) => {
            static DATA: OnceLock<regex::Regex> = OnceLock::new();
            let props = json_after_re(&html, re(&DATA, r"\bdata\s*=\s*"))
                .map(|d| d["initialProps"].clone())
                .filter(|p| p.is_object())
                .ok_or_else(|| {
                    if signed_out {
                        ExtractError::login("Platzi: course pages need a signed-in account; pass --cookies")
                    } else {
                        ExtractError::parse("Platzi: no course data in the page")
                    }
                })?;
            Ok(Extracted::Playlist(Playlist {
                id: jstr(&props, &["course", "id"]).unwrap_or(name.clone()),
                title: jstr(&props, &["course", "name"]).unwrap_or(name),
                extractor: "PlatziCourse".into(),
                webpage_url: url.to_string(),
                uploader: None,
                entries: course_entries(&props, url),
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(page("https://platzi.com/clases/1311-next-js/12074-creando-nuestra-primera-pagina/"), Some(Page::Class("12074".into())));
        assert_eq!(page("https://courses.platzi.com/classes/1367-communication-codestream/13430-background/"), Some(Page::Class("13430".into())));
        assert_eq!(page("https://platzi.com/clases/next-js/"), Some(Page::Course("next-js".into())));
        assert_eq!(page("https://courses.platzi.com/classes/communication-codestream/"), Some(Page::Course("communication-codestream".into())));
        assert!(page("https://platzi.com/cursos/").is_none());
    }

    #[test]
    fn data() {
        let d = serde_json::json!({"initialState": {"material": {"duration": 7, "description": {"title": "Background", "content": "PHA+SGk8L3A+"},
            "videos": {"server_a": {"hls": "https://v/a.m3u8", "dash": "https://v/a.mpd"}, "x": null}}}});
        let m = class_media(&d, "13430", "https://u").unwrap();
        assert_eq!((m.title.as_str(), m.formats.len(), m.duration), ("Background", 2, Some(420.0)));
        assert_eq!(m.description.as_deref(), Some("Hi"));
        let props = serde_json::json!({"concepts": [{"materials": [{"material_type": "video", "url": "/clases/1311-next-js/12074-x/", "name": "Intro", "id": 12074}, {"material_type": "quiz", "url": "/q"}]}]});
        let e = course_entries(&props, "https://platzi.com/clases/next-js/");
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].url, "https://platzi.com/clases/1311-next-js/12074-x/");
    }
}
