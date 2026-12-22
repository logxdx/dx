//! Khan Academy videos (`khanacademy.org/<subject>/<course>/<unit>/<lesson>/v/<slug>`) and courses or units
//! (`khanacademy.org/<subject>/<course>[/<unit>]`) through the `ContentForPath` GraphQL query the web app makes, as
//! yt-dlp's KhanAcademyIE and KhanAcademyUnitIE do. The videos themselves are YouTube videos, handed to dx's YouTube
//! extractor; a unit is the playlist of its videos.

use super::common::youtube_watch;
use crate::extract::util::{enc, host, jstr, path_parts};
use crate::extract::{Entry, ExtractError, Extracted, Http, Playlist, Result};
use serde_json::{json, Value};

const PUBLISHED_CONTENT_VERSION: &str = "dc34750f0572c80f5effe7134082fe351143c1e4";
const QUERY_HASH: &str = "3712657851";

/// First path segments that are site pages, not subjects.
const RESERVED: &[&str] = &[
    "profile", "about", "login", "signup", "settings", "coach", "donate", "teacher", "district", "parents", "kids", "careers",
    "mission", "research", "search", "join", "khan-for-educators", "college-careers-more", "api", "_fastly", "humanities",
];

#[derive(Debug, PartialEq)]
enum Kind {
    Video,
    Unit,
}

pub fn matches(url: &str) -> bool {
    target(url).is_some()
}

fn target(url: &str) -> Option<(Kind, String)> {
    if host(url) != "khanacademy.org" {
        return None;
    }
    let p = path_parts(url);
    if p.iter().any(|s| s.contains('&')) {
        return None;
    }
    match p.len() {
        6 if p[4] == "v" => Some((Kind::Video, p.join("/"))),
        2 | 3 if !RESERVED.contains(&p[0].as_str()) && p[1] != "v" => Some((Kind::Unit, p.join("/"))),
        _ => None,
    }
}

async fn content_for_path(http: &Http, path: &str) -> Result<Value> {
    let vars = json!({"path": path, "countryCode": "US", "kaLocale": "en", "clientPublishedContentVersion": PUBLISHED_CONTENT_VERSION});
    let api = format!(
        "https://www.khanacademy.org/api/internal/graphql/ContentForPath?fastly_cacheable=persist_until_publish&pcv={PUBLISHED_CONTENT_VERSION}\
         &hash={QUERY_HASH}&variables={}&lang=en",
        enc(&vars.to_string())
    );
    let (status, d) = http.get_json_status(&api, &[]).await?;
    if let Some(data) = d.pointer("/data/contentRoute/listedPathData").filter(|v| v.is_object()) {
        return Ok(data.clone());
    }
    let errors: Vec<String> = d["errors"].as_array().into_iter().flatten().filter_map(|e| jstr(e, &["message"])).collect();
    if errors.iter().any(|e| e.contains("No query found for this hash")) {
        return Err(ExtractError::new(
            "EXTRACTOR_FAILED",
            "Khan Academy no longer accepts the ContentForPath query version dx (and yt-dlp) sends",
        ));
    }
    if !errors.is_empty() {
        return Err(ExtractError::new("EXTRACTOR_FAILED", format!("Khan Academy API error: {}", errors.join("; "))));
    }
    if status == 404 || d.pointer("/data/contentRoute").is_some_and(Value::is_null) {
        return Err(ExtractError::unavailable(format!("Khan Academy: nothing at /{path}")));
    }
    Err(ExtractError::parse("Khan Academy: unexpected API answer"))
}

fn video_entry(v: &Value) -> Option<Extracted> {
    Some(Extracted::Url { url: youtube_watch(&jstr(v, &["youtubeId"])?)? })
}

/// The videos of the unit the path names (or of the whole course).
fn unit_playlist(content: &Value, path: &str) -> Option<Playlist> {
    let course = &content["course"];
    let want = format!("/{path}");
    let unit = course["unitChildren"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|u| jstr(u, &["relativeUrl"]).as_deref() == Some(want.as_str()))
        .unwrap_or(course);
    let mut parents: Vec<&Value> = unit["unitChildren"].as_array().map(|a| a.iter().collect()).unwrap_or_default();
    parents.push(unit);
    let mut entries = Vec::new();
    for parent in parents {
        for lesson in parent["allOrderedChildren"].as_array().into_iter().flatten() {
            for c in lesson["curatedChildren"].as_array().into_iter().flatten() {
                if c["contentKind"] != "Video" {
                    continue;
                }
                let Some(u) = jstr(c, &["canonicalUrl"]) else { continue };
                entries.push(Entry {
                    url: crate::extract::util::url_join("https://www.khanacademy.org", &u),
                    title: jstr(c, &["translatedTitle"]),
                    ..Default::default()
                });
            }
        }
    }
    Some(Playlist {
        id: jstr(unit, &["id"]).unwrap_or_else(|| path.to_string()),
        title: jstr(unit, &["translatedTitle"]).unwrap_or_else(|| path.to_string()),
        extractor: "khanacademy:unit".into(),
        webpage_url: format!("https://www.khanacademy.org/{path}"),
        uploader: None,
        entries,
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (kind, path) = target(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let content = content_for_path(http, &path).await?;
    match kind {
        Kind::Video => video_entry(&content["content"]).ok_or_else(|| ExtractError::unavailable("Khan Academy: this page has no video")),
        Kind::Unit => unit_playlist(&content, &path)
            .map(Extracted::Playlist)
            .ok_or_else(|| ExtractError::unavailable("Khan Academy: no course on this page")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(
            target("https://www.khanacademy.org/computing/computer-science/cryptography/crypt/v/one-time-pad"),
            Some((Kind::Video, "computing/computer-science/cryptography/crypt/v/one-time-pad".into()))
        );
        assert_eq!(target("https://www.khanacademy.org/computing/computer-science/cryptography"), Some((Kind::Unit, "computing/computer-science/cryptography".into())));
        assert_eq!(target("https://www.khanacademy.org/computing/computer-science"), Some((Kind::Unit, "computing/computer-science".into())));
        assert_eq!(target("https://www.khanacademy.org/profile/me"), None);
        assert_eq!(target("https://www.khanacademy.org/computing"), None);
    }

    #[test]
    fn units() {
        let c = json!({"course": {"id": "x301707a0", "translatedTitle": "Computer science theory", "unitChildren": [
            {"id": "x48c910b6", "relativeUrl": "/computing/computer-science/cryptography", "translatedTitle": "Cryptography",
             "allOrderedChildren": [{"curatedChildren": [
                {"contentKind": "Video", "canonicalUrl": "/computing/computer-science/cryptography/crypt/v/one-time-pad", "translatedTitle": "The one-time pad"},
                {"contentKind": "Exercise", "canonicalUrl": "/e"}]}]}]}});
        let p = unit_playlist(&c, "computing/computer-science/cryptography").unwrap();
        assert_eq!(p.id, "x48c910b6");
        assert_eq!(p.entries.len(), 1);
        let all = unit_playlist(&c, "computing/computer-science").unwrap();
        assert_eq!(all.id, "x301707a0");
        assert_eq!(all.entries.len(), 1);
        assert!(matches!(video_entry(&json!({"youtubeId": "FlIG3TvQCBQ"})), Some(Extracted::Url { .. })));
    }
}
