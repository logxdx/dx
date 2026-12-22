//! Dailymotion: videos (`dailymotion.com/video/<id>`, `dai.ly/<id>`, player embeds, `lequipe.fr/video/<id>`) through
//! the player's metadata endpoint, which hands out an HLS master playlist and subtitle links; playlists
//! (`/playlist/<xid>`), channels (`/user/<name>`, `/<name>`) and searches (`/search/<terms>/videos`) through the
//! GraphQL API with the web app's own client token.

use crate::extract::util::{date_from_unix, host, jnum, jstr, path_parts, query_param};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle, Thumbnail};
use serde_json::Value;

pub fn matches(url: &str) -> bool {
    video_id(url).is_some() || list(url).is_some()
}

/// `dailymotion.com`, `dailymotion.fr`, `geo.dailymotion.com`, `touch.dailymotion.com`, ...
fn is_dm(h: &str) -> bool {
    let h = h.strip_prefix("geo.").or_else(|| h.strip_prefix("touch.")).unwrap_or(h);
    h.strip_prefix("dailymotion.").is_some_and(|tld| (2..=3).contains(&tld.len()) && tld.chars().all(|c| c.is_ascii_alphabetic()))
}

fn video_id(url: &str) -> Option<String> {
    let h = host(url);
    let parts = path_parts(url);
    let ok = |s: &str| (s.len() >= 5 && s.chars().all(|c| c.is_ascii_alphanumeric())).then(|| s.to_string());
    if h == "dai.ly" {
        return parts.first().and_then(|s| ok(s));
    }
    if h == "lequipe.fr" {
        return match parts.as_slice() {
            [v, id] if v == "video" => ok(id),
            _ => None,
        };
    }
    if !is_dm(&h) {
        return None;
    }
    if let Some(v) = query_param(url, "video") {
        return ok(&v);
    }
    // `/swf/<id>_<slug>` (the old Flash player), without `/video/`.
    if let [swf, id] = parts.as_slice() {
        if swf == "swf" {
            return ok(id.split('_').next().unwrap_or(id));
        }
    }
    let i = parts.iter().position(|p| p == "video")?;
    // `/video/x5kesuj_office-christmas-party...`: the id is before the first `_`.
    parts.get(i + 1).and_then(|s| ok(s.split('_').next().unwrap_or(s)))
}

#[derive(Debug, PartialEq)]
enum List {
    /// A playlist (`/playlist/<xid>`, a player with `?playlist=`).
    Collection(String),
    /// A channel (`/user/<name>`, `/<name>`).
    Channel(String),
    Search(String),
}

const RESERVED: &[&str] = &[
    "embed", "swf", "video", "playlist", "search", "crawler", "player", "player.html", "signin", "signup", "settings", "library",
    "following", "notifications", "upload", "legal", "partner", "contact", "cookies", "help", "about", "explore", "trending",
    "news", "tv", "us", "fr", "de", "es", "it", "gb", "uk", "en", "live", "watch", "studio", "jobs", "press",
];

fn list(url: &str) -> Option<List> {
    if !is_dm(&host(url)) || video_id(url).is_some() {
        return None;
    }
    let p = path_parts(url);
    let xid = |s: &str| (s.starts_with('x') && s.len() > 1 && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())).then(|| s.to_string());
    let name_ok = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.');
    if let Some(pl) = query_param(url, "playlist") {
        if p.first().is_some_and(|f| f.starts_with("player")) {
            return xid(&pl).map(List::Collection);
        }
    }
    match p.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["playlist", id, ..] => xid(id.split('_').next().unwrap_or(id)).map(List::Collection),
        ["search", q, "videos"] => {
            let q = url::form_urlencoded::parse(format!("q={q}").as_bytes()).next()?.1.into_owned();
            (!q.trim().is_empty()).then(|| List::Search(q))
        }
        ["user", name, ..] | ["old", "user", name, ..] if name_ok(name) => Some(List::Channel(name.to_string())),
        [name] if name_ok(name) && !RESERVED.contains(&name.to_ascii_lowercase().as_str()) && !name.contains('.') => Some(List::Channel(name.to_string())),
        _ => None,
    }
}

const GRAPHQL: &str = "https://graphql.api.dailymotion.com/";

/// An app token for the GraphQL API, as the web player gets one.
async fn token(http: &Http) -> Result<String> {
    let body = http
        .post_form(
            &format!("{GRAPHQL}oauth/token"),
            &[("client_id", "f1a362d288c1b98099c7"), ("client_secret", "eea605b96e01c796ff369935357eca920c5da4c5"), ("grant_type", "client_credentials")],
            &[],
        )
        .await?;
    let v: Value = serde_json::from_str(&body).map_err(|_| ExtractError::parse("Dailymotion: token answer is not JSON"))?;
    jstr(&v, &["access_token"]).ok_or_else(|| ExtractError::parse("Dailymotion gave no API token"))
}

async fn graphql(http: &Http, auth: &str, body: Value) -> Result<Value> {
    let v = http.post_json(GRAPHQL, &body, &[("Authorization", auth), ("Origin", "https://www.dailymotion.com")]).await?;
    if v["data"].is_null() {
        let msg = v["errors"].as_array().and_then(|e| e.first()).and_then(|e| jstr(e, &["message"])).unwrap_or_else(|| "no data".into());
        return Err(ExtractError::unavailable(format!("Dailymotion: {msg}")));
    }
    Ok(v["data"].clone())
}

/// A playlist, a channel's videos or a search, 100 (search: 20) at a time, up to 5000.
async fn extract_list(http: &Http, url: &str, l: List) -> Result<Extracted> {
    let auth = format!("Bearer {}", token(http).await?);
    let mut entries = Vec::new();
    let mut title = None;
    let size = if matches!(l, List::Search(_)) { 20 } else { 100 };
    for page in 1..=(5000 / size) {
        let (data, videos) = match &l {
            List::Collection(id) | List::Channel(id) => {
                let kind = if matches!(l, List::Collection(_)) { "collection" } else { "channel" };
                let q = format!(
                    "{{ {kind}(xid: \"{}\") {{ {} videos(allowExplicit: true, first: {size}, page: {page}) {{ edges {{ node {{ xid url title duration }} }} }} }} }}",
                    id.replace(['"', '\\'], ""),
                    if kind == "collection" { "name" } else { "displayName" }
                );
                let d = graphql(http, &auth, serde_json::json!({ "query": q })).await?;
                let obj = d[kind].clone();
                if obj.is_null() {
                    return Err(ExtractError::unavailable(format!("Dailymotion has no {kind} {id}")));
                }
                (obj.clone(), obj["videos"].clone())
            }
            List::Search(term) => {
                let q = "query SEARCH_QUERY( $query: String! $page: Int $limit: Int ) { search { videos( query: $query first: $limit page: $page ) { edges { node { xid title duration } } } } } ";
                let d = graphql(http, &auth, serde_json::json!({ "operationName": "SEARCH_QUERY", "query": q, "variables": { "limit": size, "page": page, "query": term } })).await?;
                (Value::Null, d["search"]["videos"].clone())
            }
        };
        title = title.or_else(|| jstr(&data, &["name"]).or_else(|| jstr(&data, &["displayName"])));
        let edges = videos["edges"].as_array().cloned().unwrap_or_default();
        for e in &edges {
            let n = &e["node"];
            let Some(xid) = jstr(n, &["xid"]) else { continue };
            entries.push(Entry {
                url: jstr(n, &["url"]).unwrap_or_else(|| format!("https://www.dailymotion.com/video/{xid}")),
                id: Some(xid),
                title: jstr(n, &["title"]),
                duration: jnum(n, &["duration"]),
                uploader: None,
            });
        }
        if edges.len() < size {
            break;
        }
    }
    if entries.is_empty() && matches!(l, List::Search(_)) {
        return Err(ExtractError::unavailable("Dailymotion's search API gave no results for this query"));
    }
    let (id, extractor, page) = match &l {
        List::Collection(id) => (id.clone(), "dailymotion:playlist", format!("https://www.dailymotion.com/playlist/{id}")),
        List::Channel(id) => (id.clone(), "dailymotion:user", format!("https://www.dailymotion.com/{id}")),
        List::Search(q) => (q.clone(), "dailymotion:search", url.to_string()),
    };
    Ok(Extracted::Playlist(Playlist {
        title: title.clone().unwrap_or_else(|| id.clone()),
        uploader: if matches!(l, List::Channel(_)) { title } else { None },
        id,
        extractor: extractor.into(),
        webpage_url: page,
        entries,
    }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(l) = list(url) {
        return extract_list(http, url, l).await;
    }
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let d: Value = http.get_json(&format!("https://www.dailymotion.com/player/metadata/video/{id}"), &[]).await?;
    if let Some(msg) = jstr(&d, &["error", "message"]).or_else(|| jstr(&d, &["error", "title"])) {
        return Err(ExtractError::unavailable(format!("Dailymotion: {msg}")));
    }
    let mut formats = Vec::new();
    if let Some(q) = d.get("qualities").and_then(Value::as_object) {
        for (name, list) in q {
            for (k, item) in list.as_array().into_iter().flatten().enumerate() {
                let (Some(u), Some(t)) = (jstr(item, &["url"]), jstr(item, &["type"])) else { continue };
                if t.contains("mpegURL") {
                    formats.push(Format::hls(&format!("hls-{name}{}", if k > 0 { format!("-{k}") } else { String::new() }), &u));
                } else if t.starts_with("video/mp4") {
                    let mut f = Format::http(&format!("http-{name}"), &u, "mp4");
                    f.height = name.parse().ok();
                    formats.push(f);
                }
            }
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Dailymotion returned no streams (private, geo-blocked or removed)"));
    }
    let mut subtitles = std::collections::BTreeMap::new();
    if let Some(subs) = d.pointer("/subtitles/data").and_then(Value::as_object) {
        for (lang, s) in subs {
            let list: Vec<Subtitle> = s["urls"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(|u| Subtitle { url: u.to_string(), ext: if u.ends_with(".vtt") { "vtt".into() } else { "srt".into() }, name: jstr(s, &["label"]) })
                .collect();
            if !list.is_empty() {
                subtitles.insert(lang.clone(), list);
            }
        }
    }
    let mut thumbnails: Vec<Thumbnail> = d
        .get("posters")
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .filter_map(|(h, u)| Some(Thumbnail { url: u.as_str()?.to_string(), height: h.parse().ok(), width: None }))
                .collect()
        })
        .unwrap_or_default();
    thumbnails.sort_by_key(|t| t.height.unwrap_or(0));
    let ts = jnum(&d, &["created_time"]).map(|t| t as i64);
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(&d, &["title"]).unwrap_or_else(|| id.clone()),
        extractor: "dailymotion".into(),
        webpage_url: format!("https://www.dailymotion.com/video/{id}"),
        uploader: jstr(&d, &["owner", "screenname"]),
        uploader_id: jstr(&d, &["owner", "username"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jnum(&d, &["duration"]),
        thumbnail: thumbnails.last().map(|t| t.url.clone()),
        thumbnails,
        is_live: d.get("is_live").and_then(Value::as_bool),
        age_limit: d.get("explicit").and_then(Value::as_bool).map(|e| if e { 18 } else { 0 }),
        formats,
        subtitles,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn ids() {
        assert_eq!(super::video_id("http://www.dailymotion.com/video/x5kesuj_office-christmas").as_deref(), Some("x5kesuj"));
        assert_eq!(super::video_id("https://geo.dailymotion.com/player.html?video=x89eyek&mute=true").as_deref(), Some("x89eyek"));
        assert_eq!(super::video_id("https://dai.ly/x5kesuj").as_deref(), Some("x5kesuj"));
        assert_eq!(super::video_id("https://www.dailymotion.com/embed/video/x5kesuj").as_deref(), Some("x5kesuj"));
        assert_eq!(super::video_id("https://www.dailymotion.com/us"), None);
        assert_eq!(super::video_id("http://www.dailymotion.com/swf/video/x3n92nf").as_deref(), Some("x3n92nf"));
        assert_eq!(super::video_id("http://www.dailymotion.com/swf/x3ss1m_funny-magic-trick-barry-and-stuart_fun").as_deref(), Some("x3ss1m"));
        assert_eq!(super::video_id("https://www.lequipe.fr/video/k7MtHciueyTcrFtFKA2").as_deref(), Some("k7MtHciueyTcrFtFKA2"));
        assert_eq!(super::video_id("https://geo.dailymotion.com/player/x86gw.html?video=k46oCapRs4iikoz9DWy").as_deref(), Some("k46oCapRs4iikoz9DWy"));
        assert_eq!(super::video_id("https://www.dailymotion.com/crawler/video/x8u4owg").as_deref(), Some("x8u4owg"));
    }

    #[test]
    fn lists() {
        use super::{list, List};
        assert_eq!(list("http://www.dailymotion.com/playlist/xv4bw_nqtv_sport/1#video=xl8v3q"), Some(List::Collection("xv4bw".into())));
        assert_eq!(list("https://geo.dailymotion.com/player/xf7zn.html?playlist=x7wdsj"), Some(List::Collection("x7wdsj".into())));
        assert_eq!(list("http://www.dailymotion.com/search/king of turtles/videos"), Some(List::Search("king of turtles".into())));
        assert_eq!(list("https://www.dailymotion.com/search/king%20of%20turtles/videos"), Some(List::Search("king of turtles".into())));
        assert_eq!(list("https://www.dailymotion.com/user/nqtv"), Some(List::Channel("nqtv".into())));
        assert_eq!(list("http://www.dailymotion.com/user/UnderProject"), Some(List::Channel("UnderProject".into())));
        assert_eq!(list("https://www.dailymotion.com/nqtv"), Some(List::Channel("nqtv".into())));
        assert_eq!(list("https://www.dailymotion.com/video/x5kesuj"), None);
        assert_eq!(list("https://www.dailymotion.com/us"), None);
        assert_eq!(list("https://www.dailymotion.com/"), None);
    }
}
