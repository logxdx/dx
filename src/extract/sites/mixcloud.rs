//! Mixcloud shows (`mixcloud.com/<user>/<show>/`) through the web app's GraphQL API. The stream links come
//! XOR-scrambled with a fixed key (as in yt-dlp), and are an M4A file, an HLS and a DASH rendition of the audio.
//! Exclusive (subscriber) shows answer LOGIN_REQUIRED. A user's page (`mixcloud.com/<user>/`, `/uploads/`,
//! `/favorites/`, `/listens/`, `/stream/`) and a playlist (`/<user>/playlists/<slug>/`) are playlists of shows.

use crate::extract::util::{date_from_unix, enc, host, jnum, jstr, ju64, path_parts, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};

const KEY: &[u8] = b"IFYOUWANTTHEARTISTSTOGETPAIDDONOTDOWNLOADFROMMIXCLOUD";
const RESERVED: &[&str] = &[
    "discover", "upload", "settings", "select", "pro", "about", "categories", "tag", "search", "live", "dashboard", "notifications",
    "login", "signup", "privacy", "terms", "developers", "advertising", "jobs", "help", "contact", "for-you", "trending", "feed",
    "messages", "pricing", "creators", "media",
];

pub fn matches(url: &str) -> bool {
    show(url).is_some() || list(url).is_some()
}

fn decode(s: &str) -> String {
    url::form_urlencoded::parse(format!("x={s}").as_bytes()).next().map(|(_, v)| v.into_owned()).unwrap_or_default()
}

/// A list of shows: a user's uploads, favorites, listens or stream (`mixcloud.com/<user>/[<kind>/]`), or a playlist
/// (`mixcloud.com/<user>/playlists/<slug>/`).
#[derive(Debug, PartialEq)]
enum List {
    User(String, String),
    Playlist(String, String),
}

fn list(url: &str) -> Option<List> {
    if !matches!(host(url).as_str(), "mixcloud.com" | "beta.mixcloud.com") {
        return None;
    }
    let p = path_parts(url);
    match p.as_slice() {
        [user] if !RESERVED.contains(&user.as_str()) => Some(List::User(decode(user), "uploads".into())),
        [user, kind] if !RESERVED.contains(&user.as_str()) && matches!(kind.as_str(), "uploads" | "favorites" | "listens" | "stream") => {
            Some(List::User(decode(user), kind.clone()))
        }
        [user, pl, slug] if pl == "playlists" && !RESERVED.contains(&user.as_str()) => Some(List::Playlist(decode(user), decode(slug))),
        _ => None,
    }
}

/// Pages through a user's list or a playlist with the GraphQL API (100 shows a page), as yt-dlp's playlist classes do.
async fn extract_list(http: &Http, which: List) -> Result<Extracted> {
    let (root, user, slug, items_key, title_key, node) = match &which {
        List::User(u, k) => ("user", u.clone(), k.clone(), k.clone(), "displayName", "slug url owner { username }"),
        List::Playlist(u, s) => ("playlist", u.clone(), s.clone(), "items".to_string(), "name", "cloudcast { slug url owner { username } }"),
    };
    let lookup = if root == "playlist" {
        format!(r#"username: "{}", slug: "{}""#, gql_str(&user), gql_str(&slug))
    } else {
        format!(r#"username: "{}""#, gql_str(&user))
    };
    let mut entries = Vec::new();
    let mut after = String::new();
    let mut title = None;
    for _ in 0..200 {
        let q = format!(
            "{{ {root}Lookup(lookup: {{{lookup}}}) {{ {title_key} {items_key}(first: 100{after}) {{ edges {{ node {{ {node} }} }} pageInfo {{ endCursor hasNextPage }} }} }} }}"
        );
        let d = http.get_json(&format!("https://app.mixcloud.com/graphql?query={}", enc(&q)), &[("Accept", "application/json")]).await?;
        let l = d.pointer(&format!("/data/{root}Lookup")).filter(|c| c.is_object()).ok_or_else(|| ExtractError::unavailable("Mixcloud: not found"))?;
        title = title.or_else(|| jstr(l, &[title_key]));
        let items = &l[items_key.as_str()];
        for e in items["edges"].as_array().into_iter().flatten() {
            let c = if root == "playlist" { &e["node"]["cloudcast"] } else { &e["node"] };
            let Some(u) = jstr(c, &["url"]) else { continue };
            let id = match (jstr(c, &["owner", "username"]), jstr(c, &["slug"])) {
                (Some(o), Some(s)) => Some(format!("{o}_{s}")),
                _ => None,
            };
            entries.push(Entry { url: u, id, ..Default::default() });
        }
        let pi = &items["pageInfo"];
        match (pi["hasNextPage"].as_bool(), jstr(pi, &["endCursor"])) {
            (Some(true), Some(c)) => after = format!(r#", after: "{}""#, gql_str(&c)),
            _ => break,
        }
    }
    let title = title.unwrap_or_else(|| user.clone());
    Ok(Extracted::Playlist(Playlist {
        id: format!("{user}_{slug}"),
        title: if root == "user" { format!("{title} ({slug})") } else { title },
        extractor: if root == "user" { "mixcloud:user".into() } else { "mixcloud:playlist".into() },
        webpage_url: match &which {
            List::User(u, k) => format!("https://www.mixcloud.com/{}/{k}/", enc(u)),
            List::Playlist(u, s) => format!("https://www.mixcloud.com/{}/playlists/{}/", enc(u), enc(s)),
        },
        uploader: Some(user),
        entries,
    }))
}

fn show(url: &str) -> Option<(String, String)> {
    if !matches!(host(url).as_str(), "mixcloud.com" | "beta.mixcloud.com") {
        return None;
    }
    let p = path_parts(url);
    match p.as_slice() {
        [user, slug] if !RESERVED.contains(&user.as_str()) && !matches!(slug.as_str(), "stream" | "uploads" | "favorites" | "listens" | "playlists" | "reposts" | "following" | "followers") => {
            let d = |s: &str| url::form_urlencoded::parse(format!("x={s}").as_bytes()).next().map(|(_, v)| v.into_owned()).unwrap_or_default();
            Some((d(user), d(slug)))
        }
        _ => None,
    }
}

/// Unscrambles a stream link: base64, then XOR with the key.
fn unscramble(s: &str) -> Option<String> {
    let raw = crate::extract::util::base64_decode(s)?;
    let out: Vec<u8> = raw.iter().zip(KEY.iter().cycle()).map(|(c, k)| c ^ k).collect();
    String::from_utf8(out).ok().filter(|u| u.starts_with("http"))
}

fn gql_str(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(l) = list(url) {
        return extract_list(http, l).await;
    }
    let (user, slug) = show(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let q = format!(
        r#"{{ cloudcastLookup(lookup: {{username: "{}", slug: "{}"}}) {{ id name description audioLength publishDate plays isExclusive restrictedReason favorites {{ totalCount }} owner {{ displayName username }} picture(width: 1024, height: 1024) {{ url }} tags {{ tag {{ name }} }} streamInfo {{ url hlsUrl dashUrl }} }} }}"#,
        gql_str(&user),
        gql_str(&slug)
    );
    let d = http.get_json(&format!("https://app.mixcloud.com/graphql?query={}", enc(&q)), &[("Accept", "application/json")]).await?;
    let c = d.pointer("/data/cloudcastLookup").filter(|c| c.is_object()).ok_or_else(|| ExtractError::unavailable("Mixcloud: show not found"))?;
    match jstr(c, &["restrictedReason"]).as_deref() {
        None => {}
        Some("tracklist") => return Err(ExtractError::new("GEO_BLOCKED", "Mixcloud: not available in your country for licensing reasons (try --proxy)")),
        Some("repeat_play") => return Err(ExtractError::unavailable("Mixcloud: play limit for this show reached")),
        Some(r) => return Err(ExtractError::unavailable(format!("Mixcloud: show restricted ({r})"))),
    }
    let si = &c["streamInfo"];
    let mut formats = Vec::new();
    if let Some(u) = jstr(si, &["url"]).and_then(|s| unscramble(&s)) {
        let ext = crate::extract::util::url_ext(&u).unwrap_or_else(|| "m4a".into());
        formats.push(Format::http("http", &u, &ext).audio_only("mp4a.40.2"));
    }
    if let Some(u) = jstr(si, &["hlsUrl"]).and_then(|s| unscramble(&s)) {
        let mut f = Format::hls("hls", &u).audio_only("mp4a.40.2");
        f.ext = "m4a".into();
        formats.push(f);
    }
    if let Some(u) = jstr(si, &["dashUrl"]).and_then(|s| unscramble(&s)) {
        let mut f = Format::dash("dash", &u).audio_only("mp4a.40.2");
        f.ext = "m4a".into();
        formats.push(f);
    }
    if formats.is_empty() {
        if c.get("isExclusive").and_then(serde_json::Value::as_bool) == Some(true) {
            return Err(ExtractError::login("Mixcloud: this show is for the uploader's subscribers (pass --cookies)"));
        }
        return Err(ExtractError::unavailable("Mixcloud gave no stream for this show"));
    }
    let ts = jstr(c, &["publishDate"]).and_then(|t| unix_from_iso(&t));
    Ok(Extracted::Video(Media {
        id: format!("{user}_{slug}"),
        title: jstr(c, &["name"]).unwrap_or_else(|| slug.clone()),
        extractor: "mixcloud".into(),
        webpage_url: format!("https://www.mixcloud.com/{user}/{slug}/"),
        description: jstr(c, &["description"]),
        uploader: jstr(c, &["owner", "displayName"]),
        uploader_id: jstr(c, &["owner", "username"]),
        duration: jnum(c, &["audioLength"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        view_count: ju64(c, &["plays"]),
        like_count: ju64(c, &["favorites", "totalCount"]),
        tags: c["tags"].as_array().map(|a| a.iter().filter_map(|t| jstr(t, &["tag", "name"])).collect()).unwrap_or_default(),
        thumbnail: jstr(c, &["picture", "url"]),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shows_and_links() {
        assert_eq!(show("http://www.mixcloud.com/dholbach/cryptkeeper/"), Some(("dholbach".into(), "cryptkeeper".into())));
        assert_eq!(show("https://www.mixcloud.com/gillespeterson/caribou-7-inch-vinyl-mix-chat/"), Some(("gillespeterson".into(), "caribou-7-inch-vinyl-mix-chat".into())));
        assert_eq!(show("https://www.mixcloud.com/FirstEar/stream/"), None);
        assert_eq!(show("https://www.mixcloud.com/discover/jazz/"), None);
        assert_eq!(list("http://www.mixcloud.com/dholbach/"), Some(List::User("dholbach".into(), "uploads".into())));
        assert_eq!(list("http://www.mixcloud.com/dholbach/favorites/"), Some(List::User("dholbach".into(), "favorites".into())));
        assert_eq!(list("https://www.mixcloud.com/FirstEar/stream/"), Some(List::User("FirstEar".into(), "stream".into())));
        assert_eq!(
            list("https://www.mixcloud.com/maxvibes/playlists/jazzcat-on-ness-radio/"),
            Some(List::Playlist("maxvibes".into(), "jazzcat-on-ness-radio".into()))
        );
        assert_eq!(list("https://www.mixcloud.com/dholbach/cryptkeeper/"), None);
        assert_eq!(list("https://www.mixcloud.com/discover/"), None);
        assert_eq!(show("https://www.mixcloud.com/maxvibes/playlists/x/"), None);
        let x: Vec<u8> = b"https://a.mixcloud.com/x.m4a".iter().zip(KEY.iter().cycle()).map(|(c, k)| c ^ k).collect();
        assert_eq!(unscramble(&crate::ogg_opus::base64(&x)).as_deref(), Some("https://a.mixcloud.com/x.m4a"));
    }
}
