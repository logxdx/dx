//! egghead.io through its public API: a lesson (`egghead.io/lessons/<slug>`, also `/api/v1/lessons/<slug>`) with its
//! HLS and DASH streams, and a course or playlist (`egghead.io/courses/<slug>`, `/playlists/<slug>`) as its lessons.

use crate::extract::util::{date_from_unix, jnum, jstr, unix_from_iso, url_ext};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};

const API: &str = "https://app.egghead.io/api/v1/";

#[derive(Debug, PartialEq)]
enum Kind {
    Lesson(String),
    Course(String),
}

fn kind(url: &str) -> Option<Kind> {
    let re = crate::extract::util::regex_cached(r"^https?://(?:app\.)?egghead\.io/(?:(?:api/v1/)?(lessons)|(?:course|playlist)s)/([^/?#&]+)").ok()?;
    let c = re.captures(url)?;
    let id = c[2].to_string();
    Some(if c.get(1).is_some() { Kind::Lesson(id) } else { Kind::Course(id) })
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let k = kind(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let not_found = |e: crate::extract::ExtractError| if e.code == "NOT_FOUND" { ExtractError::unavailable("egghead.io: no such page") } else { e };
    match k {
        Kind::Course(slug) => {
            let lessons = http.get_json(&format!("{API}series/{slug}/lessons"), &[]).await.map_err(not_found)?;
            let entries: Vec<Entry> = lessons
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|l| {
                    Some(Entry { url: jstr(l, &["http_url"]).filter(|u| u.starts_with("http"))?, id: jstr(l, &["id"]), title: jstr(l, &["title"]), duration: jnum(l, &["duration"]), ..Default::default() })
                })
                .collect();
            let course = http.get_json(&format!("{API}series/{slug}"), &[]).await.unwrap_or_default();
            Ok(Extracted::Playlist(Playlist {
                id: jstr(&course, &["id"]).unwrap_or(slug.clone()),
                title: jstr(&course, &["title"]).unwrap_or(slug),
                extractor: "egghead:course".into(),
                webpage_url: url.to_string(),
                uploader: jstr(&course, &["instructor", "full_name"]),
                entries,
            }))
        }
        Kind::Lesson(slug) => {
            let l = http.get_json(&format!("{API}lessons/{slug}"), &[]).await.map_err(not_found)?;
            let id = jstr(&l, &["id"]).ok_or_else(|| ExtractError::parse("egghead.io: lesson without an id"))?;
            let mut formats = Vec::new();
            for (k, u) in l["media_urls"].as_object().into_iter().flatten() {
                let Some(u) = u.as_str().filter(|u| u.starts_with("http")) else { continue };
                match url_ext(u).as_deref() {
                    Some("m3u8") => formats.push(Format::hls("hls", u)),
                    Some("mpd") => formats.push(Format::dash("dash", u)),
                    e => formats.push(Format::http(k, u, e.unwrap_or("mp4"))),
                }
            }
            if formats.is_empty() {
                return Err(ExtractError::login("egghead.io: this lesson is for members; pass --cookies from a signed-in browser session"));
            }
            let ts = jstr(&l, &["published_at"]).and_then(|t| unix_from_iso(&t));
            Ok(Extracted::Video(Media {
                id,
                title: jstr(&l, &["title"]).unwrap_or(slug),
                extractor: "egghead:lesson".into(),
                webpage_url: jstr(&l, &["http_url"]).unwrap_or_else(|| url.to_string()),
                description: jstr(&l, &["summary"]),
                thumbnail: jstr(&l, &["thumb_nail"]),
                timestamp: ts,
                upload_date: ts.map(date_from_unix),
                duration: jnum(&l, &["duration"]),
                view_count: jnum(&l, &["plays_count"]).map(|n| n as u64),
                tags: l["tag_list"].as_array().map(|a| a.iter().filter_map(|t| t.as_str().map(str::to_string)).collect()).unwrap_or_default(),
                formats,
                ..Default::default()
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(kind("https://egghead.io/lessons/javascript-linear-data-flow-with-container-style-types-box"), Some(Kind::Lesson("javascript-linear-data-flow-with-container-style-types-box".into())));
        assert_eq!(kind("https://egghead.io/api/v1/lessons/react-add-redux-to-a-react-application"), Some(Kind::Lesson("react-add-redux-to-a-react-application".into())));
        assert_eq!(kind("https://app.egghead.io/playlists/professor-frisby"), Some(Kind::Course("professor-frisby".into())));
        assert_eq!(kind("https://egghead.io/courses/professor-frisby-introduces-composable-functional-javascript"), Some(Kind::Course("professor-frisby-introduces-composable-functional-javascript".into())));
        assert!(!matches("https://egghead.io/q/react"));
    }
}
