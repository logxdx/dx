//! Allstar game clips through its GraphQL API: a clip or montage (`allstar.gg/clip?clip=<id>`,
//! `allstar.gg/montage?montage=<id>`) and a player's clips, montages or mobile clips as a list
//! (`allstar.gg/u/<user>`, `allstar.gg/profile?user=<user>`, with `?view=Montages|Mobile Clips` and `&game=<n>`).

use crate::extract::util::{date_from_unix, host, jnum, jstr, ju64, path_parts, query_param, unix_from_iso, url_join};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::{json, Value};

const API: &str = "https://a1.allstar.gg/graphql";
const FIELDS: &str = "_id clipImageSource clipImageThumb clipLink clipTitle createdDate shareId user { _id } username views";
const EXTRA: &str = "clipLength clipSizeBytes";

#[derive(Debug, PartialEq)]
enum Kind {
    /// ("clip" | "montage", id)
    Video(String, String),
    Profile(String),
}

fn kind(url: &str) -> Option<Kind> {
    if host(url) != "allstar.gg" {
        return None;
    }
    let p = path_parts(url);
    let p: Vec<&str> = p.iter().map(String::as_str).collect();
    let ok = |s: &str| !s.is_empty() && !s.contains(['/', '?', '#', '&']);
    match p.as_slice() {
        [t @ ("clip" | "montage")] => query_param(url, t).filter(|id| ok(id)).map(|id| Kind::Video(t.to_string(), id)),
        ["profile"] => query_param(url, "user").filter(|id| ok(id)).map(Kind::Profile),
        ["u", user, ..] if ok(user) => Some(Kind::Profile(user.to_string())),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

async fn gql(http: &Http, query: &str, vars: Value) -> Result<Value> {
    let r = http.post_json(API, &json!({"variables": vars, "query": query}), &[]).await?;
    if let Some(errs) = r["errors"].as_array().filter(|e| !e.is_empty()) {
        let msg: Vec<String> = errs.iter().filter_map(|e| jstr(e, &["message"])).collect();
        return Err(ExtractError::new("EXTRACTOR_FAILED", format!("Allstar: {}", msg.join("; "))));
    }
    Ok(r["data"].clone())
}

/// A media path or link as an https URL (`b2://<bucket>/<path>` links need the resolver query instead).
fn media_url(path: &str) -> Option<String> {
    if path.is_empty() || path.starts_with("b2://") {
        return None;
    }
    Some(url_join("https://media.allstar.gg/", path))
}

/// The clip's details from the legacy fields, with the playable link and thumbnail from the current `clip` query.
fn media(v: &Value, resolved: &Value) -> Option<Media> {
    let id = jstr(v, &["_id"])?;
    let link = jstr(resolved, &["url"]).or_else(|| jstr(v, &["clipLink"]).and_then(|l| media_url(&l)))?;
    let basename = if link.contains("/clips/") { "clip" } else { "montage" };
    let mut f = Format::http("mp4", &link, "mp4");
    f.filesize = ju64(v, &["clipSizeBytes"]).or_else(|| ju64(resolved, &["bytes"]));
    let ts = jnum(v, &["createdDate"]).map(|ms| (ms / 1000.0) as i64).or_else(|| jstr(resolved, &["createdAt"]).and_then(|t| unix_from_iso(&t)));
    Some(Media {
        webpage_url: format!("https://allstar.gg/{basename}?{basename}={id}"),
        title: jstr(v, &["clipTitle"]).or_else(|| jstr(resolved, &["title"])).unwrap_or_else(|| id.clone()),
        id,
        extractor: "Allstar".into(),
        duration: jnum(v, &["clipLength"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        uploader: jstr(v, &["username"]),
        uploader_id: jstr(v, &["user", "_id"]),
        view_count: ju64(v, &["views"]),
        thumbnail: jstr(resolved, &["thumb"]).or_else(|| jstr(v, &["clipImageThumb"]).and_then(|t| media_url(&t))),
        formats: vec![f],
        ..Default::default()
    })
}

async fn resolve(http: &Http, id: &str) -> Value {
    let q = "query ($id: String!) { clip(id: $id) { bytes createdAt title url(orientation: LANDSCAPE) thumb: thumbnailUrl(style: STANDARD) } }";
    gql(http, q, json!({"id": id})).await.map(|d| d["clip"].clone()).unwrap_or(Value::Null)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Video(t, id) => {
            let q = if t == "clip" {
                format!("query ($id: String!) {{ video: getClip(clipIdentifier: $id) {{ {FIELDS} {EXTRA} }} }}")
            } else {
                format!("query ($id: String!) {{ video: getMontage(clipIdentifier: $id) {{ {FIELDS} }} }}")
            };
            let d = gql(http, &q, json!({"id": id})).await?;
            let v = &d["video"];
            if !v.is_object() {
                return Err(ExtractError::unavailable(format!("Allstar: no such {t} (removed?)")));
            }
            let resolved = resolve(http, &jstr(v, &["_id"]).unwrap_or(id)).await;
            let m = media(v, &resolved).ok_or_else(|| ExtractError::unavailable(format!("Allstar: this {t} has no video yet")))?;
            Ok(Extracted::Video(m))
        }
        Kind::Profile(user) => {
            let p = http.get_json(&format!("https://api.allstar.gg/v1/users/profile/{user}"), &[]).await.map_err(|e| match e.code {
                "NOT_FOUND" => ExtractError::unavailable("Allstar: no such user"),
                _ => e,
            })?;
            let uid = jstr(&p, &["data", "_id"]).ok_or_else(|| ExtractError::unavailable("Allstar: no such user"))?;
            let username = jstr(&p, &["data", "profile", "username"]).or_else(|| jstr(&p, &["data", "discord", "username"]));
            let view = query_param(url, "view").unwrap_or_else(|| "Clips".into());
            let game: Option<i64> = query_param(url, "game").and_then(|g| g.parse().ok());
            let (q, basename) = match view.as_str() {
                "Clips" => (
                    format!("query ($page: Int!, $user: String!, $game: Int) {{ videos: clips(search: createdDate, page: $page, user: $user, mobile: false, game: $game) {{ data {{ {FIELDS} {EXTRA} }} }} }}"),
                    "clip",
                ),
                "Montages" => (
                    format!("query ($page: Int!, $user: String!) {{ videos: montages(search: createdDate, page: $page, user: $user) {{ data {{ {FIELDS} }} }} }}"),
                    "montage",
                ),
                "Mobile Clips" => (
                    format!("query ($page: Int!, $user: String!) {{ videos: clips(search: createdDate, page: $page, user: $user, mobile: true) {{ data {{ {FIELDS} {EXTRA} }} }} }}"),
                    "clip",
                ),
                other => return Err(ExtractError::unsupported(&format!("Allstar profile view {other:?}"))),
            };
            let mut entries = Vec::new();
            for page in 1..=500 {
                let d = gql(http, &q, json!({"user": uid, "page": page, "game": game})).await?;
                let list = d["videos"]["data"].as_array().cloned().unwrap_or_default();
                for v in &list {
                    let Some(id) = jstr(v, &["_id"]) else { continue };
                    entries.push(Entry {
                        url: format!("https://allstar.gg/{basename}?{basename}={id}"),
                        title: jstr(v, &["clipTitle"]),
                        duration: jnum(v, &["clipLength"]),
                        uploader: jstr(v, &["username"]),
                        id: Some(id),
                    });
                }
                if list.is_empty() {
                    break;
                }
            }
            let short = view.to_ascii_lowercase().split(' ').next().unwrap_or("clips").to_string();
            let g = game.map(|g| g.to_string());
            let id = [Some(uid.clone()), Some(short), g.clone()].into_iter().flatten().collect::<Vec<_>>().join("-");
            let title = [username.clone().or(Some(user.clone())), Some(view.clone()), g].into_iter().flatten().collect::<Vec<_>>().join(" - ");
            Ok(Extracted::Playlist(Playlist { id, title, extractor: "AllstarProfile".into(), webpage_url: url.to_string(), uploader: username, entries }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(kind("https://allstar.gg/clip?clip=64482c2da9eec30008a67d1b"), Some(Kind::Video("clip".into(), "64482c2da9eec30008a67d1b".into())));
        assert_eq!(kind("https://allstar.gg/montage?montage=RILJMH6QOS"), Some(Kind::Video("montage".into(), "RILJMH6QOS".into())));
        assert_eq!(kind("https://allstar.gg/clip?montage=RILJMH6QOS"), None);
        assert_eq!(kind("https://allstar.gg/profile?user=62b8bdfc9021052f7905882d"), Some(Kind::Profile("62b8bdfc9021052f7905882d".into())));
        assert_eq!(kind("https://allstar.gg/u/cherokee?game=730&view=Clips"), Some(Kind::Profile("cherokee".into())));
        assert_eq!(kind("https://allstar.gg/profile?user=cherokee&view=Mobile Clips"), Some(Kind::Profile("cherokee".into())));
        assert_eq!(kind("https://allstar.gg/"), None);
    }

    #[test]
    fn parse() {
        let v = json!({"_id": "643e", "clipLink": "62b8/montage/643e.mp4", "clipTitle": "Montage", "createdDate": "1681810448040",
            "username": "cherokee", "user": {"_id": "62b8"}, "views": 5});
        let m = media(&v, &Value::Null).unwrap();
        assert_eq!(m.formats[0].url, "https://media.allstar.gg/62b8/montage/643e.mp4");
        assert_eq!(m.webpage_url, "https://allstar.gg/montage?montage=643e");
        assert_eq!(m.upload_date.as_deref(), Some("20230418"));
        let v = json!({"_id": "69fb", "clipLink": "b2://bucket/62b8/clips/69fb.mp4", "clipLength": 26.6});
        assert!(media(&v, &Value::Null).is_none());
        let m = media(&v, &json!({"url": "https://media2.allstar.gg/62b8/clips/69fb.mp4"})).unwrap();
        assert_eq!(m.webpage_url, "https://allstar.gg/clip?clip=69fb");
    }
}
