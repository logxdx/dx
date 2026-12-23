//! Packt video courses: a course (`subscription.packtpub.com/video/<topic>/<isbn>`, `packtpub.com/mapt/video/...`)
//! lists its video sections from the public table of contents; a section
//! (`.../<isbn>/<chapter>/<section>/<slug>`) is a signed MP4 link from Packt's products API. The free sections play
//! without an account; the others answer LOGIN_REQUIRED unless --cookies carries a signed-in session (its
//! `access_token` cookie is sent as the API's bearer token, as the web app does).

use crate::extract::util::{date_from_unix, jstr, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;

const STATIC: &str = "https://static.packt-cdn.com/products/";
const ROOT: &str = r"^https?://(?:(?:www\.)?packtpub\.com/mapt|subscription\.packtpub\.com)/video/[^/]+/";

#[derive(Debug, PartialEq)]
enum Kind {
    /// course base URL, course id
    Course(String, String),
    /// course id, chapter id, section id, slug
    Video(String, String, String, Option<String>),
}

fn kind(url: &str) -> Option<Kind> {
    let re = super::common::rx(&format!(r"{ROOT}(\d+)/([^/?#]+)/([^/?#]+)(?:/([^/?&#]+))?"));
    if let Some(c) = re.captures(url) {
        return Some(Kind::Video(c[1].into(), c[2].into(), c[3].into(), c.get(4).map(|m| m.as_str().to_string())));
    }
    let re = super::common::rx(&format!(r"({ROOT}(\d+))"));
    let c = re.captures(url)?;
    Some(Kind::Course(c[1].into(), c[2].into()))
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// The bearer token of a signed-in session, from the `access_token` cookie (never logged).
fn bearer(http: &Http) -> Option<String> {
    let c = http.cookie_header("https://subscription.packtpub.com/")?;
    c.split(';').filter_map(|p| p.trim().split_once('=')).find(|(k, _)| *k == "access_token").map(|(_, v)| format!("Bearer {v}"))
}

fn entries(base: &str, toc: &Value) -> Vec<Entry> {
    let mut out = Vec::new();
    for ch in toc["chapters"].as_array().into_iter().flatten() {
        let Some(cid) = jstr(ch, &["id"]) else { continue };
        for s in ch["sections"].as_array().into_iter().flatten() {
            let Some(sid) = jstr(s, &["id"]) else { continue };
            if jstr(s, &["contentType"]).as_deref() != Some("video") {
                continue;
            }
            out.push(Entry {
                url: format!("{base}/{cid}/{sid}"),
                id: Some(sid),
                title: jstr(s, &["title"]).map(|t| t.trim().to_string()),
                ..Default::default()
            });
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Course(base, id) => {
            let toc = http.get_json(&format!("{STATIC}{id}/toc"), &[]).await?;
            let meta = http.get_json(&format!("{STATIC}{id}/summary"), &[]).await.unwrap_or(Value::Null);
            Ok(Extracted::Playlist(Playlist {
                id: id.clone(),
                title: jstr(&meta, &["title"]).unwrap_or(id),
                extractor: "PacktPubCourse".into(),
                webpage_url: base.clone(),
                uploader: None,
                entries: entries(&base, &toc),
            }))
        }
        Kind::Video(course, chapter, section, slug) => {
            let auth = bearer(http);
            let mut h: Vec<(&str, &str)> = vec![("Accept", "application/json")];
            if let Some(a) = auth.as_deref() {
                h.push(("Authorization", a));
            }
            let api = format!("https://services.packtpub.com/products-v1/products/{course}/{chapter}/{section}");
            let (status, v) = http.get_json_status(&api, &h).await?;
            if status == 400 || status == 401 || status == 403 {
                return Err(ExtractError::login("Packt: this video is locked to subscribers (pass --cookies from a signed-in session)"));
            }
            if status == 404 {
                return Err(ExtractError::unavailable("Packt: no such video"));
            }
            let file = jstr(&v, &["data"])
                .filter(|u| u.starts_with("http"))
                .ok_or_else(|| ExtractError::parse(format!("Packt: no video link ({})", jstr(&v, &["message"]).unwrap_or_default())))?;
            let meta = http.get_json(&format!("{STATIC}{course}/summary"), &[]).await.unwrap_or(Value::Null);
            let ts = jstr(&meta, &["publicationDate"]).and_then(|d| unix_from_iso(&d));
            let title = slug.as_deref().map(percent).unwrap_or_else(|| section.clone());
            Ok(Extracted::Video(Media {
                id: section.clone(),
                title,
                extractor: "PacktPub".into(),
                webpage_url: url.to_string(),
                thumbnail: jstr(&meta, &["coverImage"]),
                timestamp: ts,
                upload_date: ts.map(date_from_unix),
                formats: vec![Format::http("mp4", &file, "mp4")],
                ..Default::default()
            }))
        }
    }
}

/// `%20`-style escapes decoded (titles taken from the link).
fn percent(s: &str) -> String {
    url::form_urlencoded::parse(format!("x={}", s.replace('&', "%26")).as_bytes()).next().map(|(_, v)| v.into_owned()).unwrap_or_else(|| s.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls_and_toc() {
        assert_eq!(
            kind("https://www.packtpub.com/mapt/video/web-development/9781787122215/20528/20530/Project+Intro"),
            Some(Kind::Video("9781787122215".into(), "20528".into(), "20530".into(), Some("Project+Intro".into())))
        );
        assert_eq!(
            kind("https://subscription.packtpub.com/video/programming/9781838988906/p1/video1_1/business-card-project"),
            Some(Kind::Video("9781838988906".into(), "p1".into(), "video1_1".into(), Some("business-card-project".into())))
        );
        assert_eq!(
            kind("https://subscription.packtpub.com/video/web_development/9781787122215"),
            Some(Kind::Course("https://subscription.packtpub.com/video/web_development/9781787122215".into(), "9781787122215".into()))
        );
        assert!(kind("https://www.packtpub.com/product/x/9781787122215").is_none());
        let toc = json!({"chapters": [{"id": "20527", "sections": [{"id": "20551", "title": " Introduction ", "contentType": "video"}, {"id": "q", "contentType": "assessment"}]}]});
        let e = entries("https://subscription.packtpub.com/video/web_development/9781787122215", &toc);
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].url, "https://subscription.packtpub.com/video/web_development/9781787122215/20527/20551");
        assert_eq!(e[0].title.as_deref(), Some("Introduction"));
        assert_eq!(percent("Project+Intro"), "Project Intro");
    }
}
