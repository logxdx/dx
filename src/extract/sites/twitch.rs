//! Twitch: past broadcasts (`twitch.tv/videos/<id>`), clips (`clips.twitch.tv/<slug>`, `twitch.tv/<ch>/clip/<slug>`),
//! live channels (`twitch.tv/<channel>`), and as playlists a channel's videos (`/<ch>/videos?filter=&sort=`), top clips
//! (`/<ch>/clips?range=`), collections (`/<ch>/videos?filter=collections`) and one collection (`/collections/<id>`),
//! through the GraphQL API with the web player's public client id and the signed playback token it issues.

use crate::extract::util::{date_from_unix, enc, host, jnum, jstr, path_parts, query_param, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::{json, Value};

const CLIENT_ID: &str = "kimne78kx3ncx6brgo4mv6wki5h1ko";
const TOKEN_PARAMS: &str = r#"params: {platform: "web", playerBackend: "mediaplayer", playerType: "site"}"#;

#[derive(Debug, PartialEq)]
enum Target {
    Vod(String),
    Clip(String),
    Live(String),
    /// A collection of videos (`twitch.tv/collections/<id>`).
    Collection(String),
    /// A channel's videos: (channel, broadcast type or None for all, sort).
    Videos(String, Option<&'static str>, &'static str),
    /// A channel's top clips: (channel, period).
    Clips(String, &'static str),
    /// A channel's collections.
    Collections(String),
}

const RESERVED: &[&str] = &[
    "directory", "p", "settings", "search", "downloads", "jobs", "turbo", "subscriptions", "inventory", "wallet",
    "drops", "friends", "messages", "videos", "store", "prime", "login", "signup", "u", "moderator", "broadcast",
];

fn safe(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn target(url: &str) -> Option<Target> {
    let h = host(url);
    let p = path_parts(url);
    let t = match h.as_str() {
        // `clips.twitch.tv/<slug>`, `clips.twitch.tv/<channel>/<slug>`, `clips.twitch.tv/embed?clip=<slug>`
        "clips.twitch.tv" => match p.as_slice() {
            [e] if e == "embed" => Target::Clip(query_param(url, "clip")?),
            [slug] | [_, slug] => Target::Clip(slug.clone()),
            _ => return None,
        },
        "player.twitch.tv" => {
            if let Some(v) = query_param(url, "video") {
                Target::Vod(v.trim_start_matches('v').to_string())
            } else if let Some(c) = query_param(url, "clip") {
                Target::Clip(c)
            } else {
                Target::Live(query_param(url, "channel")?)
            }
        }
        "twitch.tv" | "go.twitch.tv" => match p.as_slice() {
            [v, id] if v == "videos" => Target::Vod(id.clone()),
            [_, v, id] if v == "v" || v == "video" => Target::Vod(id.clone()),
            [_, c, slug] | [c, slug] if c == "clip" => Target::Clip(slug.clone()),
            [c, id] if c == "collections" => Target::Collection(id.clone()),
            [ch, s] if s == "schedule" => Target::Vod(query_param(url, "vodID")?.trim_start_matches('v').to_string()).with_channel_check(ch)?,
            [ch, kind, ..] if (kind == "videos" || kind == "profile" || kind == "clips") && !RESERVED.contains(&ch.to_ascii_lowercase().as_str()) => {
                let ch = ch.to_ascii_lowercase();
                let filter = query_param(url, "filter");
                if kind == "clips" || filter.as_deref() == Some("clips") {
                    let period = match query_param(url, "range").as_deref() {
                        Some("24hr") => "LAST_DAY",
                        Some("30d") => "LAST_MONTH",
                        Some("all") => "ALL_TIME",
                        _ => "LAST_WEEK",
                    };
                    Target::Clips(ch, period)
                } else if filter.as_deref() == Some("collections") {
                    Target::Collections(ch)
                } else {
                    let broadcast = match filter.as_deref() {
                        Some("archives") => Some("ARCHIVE"),
                        Some("highlights") => Some("HIGHLIGHT"),
                        Some("uploads") => Some("UPLOAD"),
                        Some("past_premieres") => Some("PAST_PREMIERE"),
                        _ => None,
                    };
                    let sort = if query_param(url, "sort").as_deref() == Some("views") { "VIEWS" } else { "TIME" };
                    Target::Videos(ch, broadcast, sort)
                }
            }
            [ch] if !RESERVED.contains(&ch.to_ascii_lowercase().as_str()) => Target::Live(ch.to_ascii_lowercase()),
            _ => return None,
        },
        _ => return None,
    };
    let ok = match &t {
        Target::Vod(id) => !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()),
        Target::Clip(s) | Target::Live(s) | Target::Collection(s) | Target::Videos(s, ..) | Target::Clips(s, _) | Target::Collections(s) => safe(s),
    };
    ok.then_some(t)
}

impl Target {
    /// The same target when `ch` could be a channel name.
    fn with_channel_check(self, ch: &str) -> Option<Self> {
        safe(ch).then_some(self)
    }
}

pub fn matches(url: &str) -> bool {
    target(url).is_some()
}

async fn gql(http: &Http, query: String) -> Result<Value> {
    let v = http
        .post_raw(
            "https://gql.twitch.tv/gql",
            json!({ "query": query }).to_string(),
            &[("Client-ID", CLIENT_ID), ("Content-Type", "text/plain;charset=UTF-8")],
        )
        .await?;
    if let Some(msg) = v["errors"].as_array().and_then(|e| e.first()).and_then(|e| jstr(e, &["message"])) {
        return Err(ExtractError::parse(format!("Twitch API: {msg}")));
    }
    Ok(v["data"].clone())
}

fn token(t: &Value) -> Result<(String, String)> {
    Ok((
        jstr(t, &["value"]).ok_or_else(|| ExtractError::unavailable("Twitch gave no playback token"))?,
        jstr(t, &["signature"]).unwrap_or_default(),
    ))
}

/// The web app's client id, which Twitch's stored (persisted) queries answer to.
const WEB_CLIENT_ID: &str = "ue6666qo983tsx6so1t0vnawi233wa";

/// One of the web app's stored GraphQL queries, by name.
async fn persisted(http: &Http, op: &str, hash: &str, variables: Value) -> Result<Value> {
    let body = json!([{ "operationName": op, "variables": variables, "extensions": { "persistedQuery": { "version": 1, "sha256Hash": hash } } }]);
    let v = http
        .post_raw("https://gql.twitch.tv/gql", body.to_string(), &[("Client-ID", WEB_CLIENT_ID), ("Content-Type", "text/plain;charset=UTF-8")])
        .await?;
    let first = v.get(0).cloned().unwrap_or(v);
    if let Some(msg) = first["errors"].as_array().and_then(|e| e.first()).and_then(|e| jstr(e, &["message"])) {
        return Err(ExtractError::parse(format!("Twitch API: {msg}")));
    }
    Ok(first["data"].clone())
}

/// A channel's list, read page by page through one stored query.
struct Listing {
    op: &'static str,
    hash: &'static str,
    vars: Value,
    /// The list under `user` (`videos`, `clips`, `collections`).
    key: &'static str,
    /// The `__typename` of its items.
    node: &'static str,
    limit: usize,
}

fn entry_of(kind: &str, n: &Value) -> Option<Entry> {
    let id = jstr(n, &["id"])?;
    let url = match kind {
        "Video" => format!("https://www.twitch.tv/videos/{id}"),
        "Clip" => jstr(n, &["url"]).filter(|u| u.starts_with("http"))?,
        _ => format!("https://www.twitch.tv/collections/{id}"),
    };
    Some(Entry {
        url,
        id: Some(if kind == "Video" { format!("v{id}") } else { id }),
        title: jstr(n, &["title"]),
        duration: jnum(n, &["lengthSeconds"]).or_else(|| jnum(n, &["durationSeconds"])),
        uploader: jstr(n, &["owner", "displayName"]).or_else(|| jstr(n, &["broadcaster", "displayName"])),
    })
}

async fn list_pages(http: &Http, channel: &str, l: Listing) -> Result<Vec<Entry>> {
    let mut entries = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..100 {
        let mut vars = l.vars.clone();
        vars["limit"] = json!(l.limit);
        if let Some(c) = &cursor {
            vars["cursor"] = json!(c);
        }
        let d = persisted(http, l.op, l.hash, vars).await?;
        if d["user"].is_null() || jstr(&d, &["user", "id"]).is_some_and(|i| i.is_empty()) {
            return Err(ExtractError::unavailable(format!("there is no Twitch channel {channel}")));
        }
        let mut next = None;
        for e in d["user"][l.key]["edges"].as_array().into_iter().flatten() {
            let n = &e["node"];
            if jstr(n, &["__typename"]).as_deref() != Some(l.node) {
                continue;
            }
            if let Some(en) = entry_of(l.node, n) {
                entries.push(en);
                next = jstr(e, &["cursor"]);
            }
        }
        match next {
            Some(c) if Some(&c) != cursor.as_ref() => cursor = Some(c),
            _ => break,
        }
    }
    Ok(entries)
}

fn playlist(id: &str, title: String, url: &str, extractor: &str, uploader: Option<String>, entries: Vec<Entry>) -> Extracted {
    Extracted::Playlist(Playlist { id: id.to_string(), title, extractor: extractor.into(), webpage_url: url.to_string(), uploader, entries })
}

async fn extract_list(http: &Http, url: &str, t: Target) -> Result<Extracted> {
    match t {
        Target::Collection(id) => {
            let d = persisted(http, "CollectionSideBar", "016e1e4ccee0eb4698eb3bf1a04dc1c077fb746c78c82bac9a8f0289658fbd1a", json!({ "collectionID": id })).await?;
            let c = &d["collection"];
            if c.is_null() {
                return Err(ExtractError::unavailable(format!("Twitch collection {id} does not exist")));
            }
            let owner = jstr(c, &["owner", "displayName"]);
            let entries: Vec<Entry> = c["items"]["edges"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|e| jstr(&e["node"], &["__typename"]).as_deref() == Some("Video"))
                .filter_map(|e| entry_of("Video", &e["node"]).map(|en| Entry { uploader: en.uploader.or_else(|| owner.clone()), ..en }))
                .collect();
            let page = format!("https://www.twitch.tv/collections/{id}");
            Ok(playlist(&id, jstr(c, &["title"]).unwrap_or_else(|| id.clone()), &page, "twitch:collection", owner, entries))
        }
        Target::Videos(ch, broadcast, sort) => {
            let l = Listing {
                op: "FilterableVideoTower_Videos",
                hash: "67004f7881e65c297936f32c75246470629557a393788fb5a69d6d9a25a8fd5f",
                vars: json!({ "channelOwnerLogin": ch, "broadcastType": broadcast, "videoSort": sort }),
                key: "videos",
                node: "Video",
                limit: 100,
            };
            let entries = list_pages(http, &ch, l).await?;
            let label = match broadcast {
                Some("ARCHIVE") => "Past Broadcasts",
                Some("HIGHLIGHT") => "Highlights",
                Some("UPLOAD") => "Uploads",
                Some("PAST_PREMIERE") => "Past Premieres",
                _ => "All Videos",
            };
            let by = if sort == "VIEWS" { "Popular" } else { "Date" };
            Ok(playlist(&ch, format!("{ch} - {label} sorted by {by}"), url, "twitch:videos", None, entries))
        }
        Target::Clips(ch, period) => {
            let l = Listing {
                op: "ClipsCards__User",
                hash: "1cd671bfa12cec480499c087319f26d21925e9695d1f80225aae6a4354f23088",
                vars: json!({ "login": ch, "criteria": { "filter": period } }),
                key: "clips",
                node: "Clip",
                // Other page sizes skip clips.
                limit: 20,
            };
            let entries = list_pages(http, &ch, l).await?;
            let label = match period {
                "LAST_DAY" => "Top 24H",
                "LAST_MONTH" => "Top 30D",
                "ALL_TIME" => "Top All",
                _ => "Top 7D",
            };
            Ok(playlist(&ch, format!("{ch} - Clips {label}"), url, "twitch:videos:clips", None, entries))
        }
        Target::Collections(ch) => {
            let l = Listing {
                op: "ChannelCollectionsContent",
                hash: "5247910a19b1cd2b760939bf4cba4dcbd3d13bdf8c266decd16956f6ef814077",
                vars: json!({ "ownerLogin": ch }),
                key: "collections",
                node: "Collection",
                limit: 100,
            };
            let entries = list_pages(http, &ch, l).await?;
            Ok(playlist(&ch, format!("{ch} - Collections"), url, "twitch:videos:collections", None, entries))
        }
        _ => Err(ExtractError::unsupported(url)),
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match target(url).ok_or_else(|| ExtractError::unsupported(url))? {
        t @ (Target::Collection(_) | Target::Videos(..) | Target::Clips(..) | Target::Collections(_)) => extract_list(http, url, t).await,
        Target::Vod(id) => {
            let d = gql(
                http,
                format!(
                    r#"{{ video(id: "{id}") {{ title description lengthSeconds createdAt viewCount previewThumbnailURL(width: 1280, height: 720) owner {{ login displayName }} }} videoPlaybackAccessToken(id: "{id}", {TOKEN_PARAMS}) {{ value signature }} }}"#
                ),
            )
            .await?;
            let v = &d["video"];
            if v.is_null() {
                return Err(ExtractError::unavailable(format!("Twitch video {id} does not exist or was deleted")));
            }
            let (value, sig) = token(&d["videoPlaybackAccessToken"])?;
            let m3u8 = format!(
                "https://usher.ttvnw.net/vod/{id}.m3u8?allow_source=true&allow_audio_only=true&allow_spectre=true&player=twitchweb&playlist_include_framerate=true&nauth={}&nauthsig={sig}",
                enc(&value)
            );
            let ts = jstr(v, &["createdAt"]).and_then(|t| unix_from_iso(&t));
            Ok(Extracted::Video(Media {
                id: format!("v{id}"),
                title: jstr(v, &["title"]).unwrap_or_else(|| format!("Twitch video {id}")),
                extractor: "twitch:vod".into(),
                webpage_url: format!("https://www.twitch.tv/videos/{id}"),
                uploader: jstr(v, &["owner", "displayName"]),
                uploader_id: jstr(v, &["owner", "login"]),
                description: jstr(v, &["description"]),
                duration: jnum(v, &["lengthSeconds"]),
                view_count: jnum(v, &["viewCount"]).map(|x| x as u64),
                timestamp: ts,
                upload_date: ts.map(date_from_unix),
                thumbnail: jstr(v, &["previewThumbnailURL"]),
                formats: vec![Format::hls("hls", &m3u8)],
                ..Default::default()
            }))
        }
        Target::Clip(slug) => {
            let d = gql(
                http,
                format!(
                    r#"{{ clip(slug: "{slug}") {{ id title durationSeconds createdAt viewCount thumbnailURL broadcaster {{ login displayName }} videoQualities {{ quality frameRate sourceURL }} playbackAccessToken({TOKEN_PARAMS}) {{ value signature }} }} }}"#
                ),
            )
            .await?;
            let c = &d["clip"];
            if c.is_null() {
                return Err(ExtractError::unavailable(format!("Twitch clip {slug} does not exist")));
            }
            let (value, sig) = token(&c["playbackAccessToken"])?;
            let formats: Vec<Format> = c["videoQualities"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|q| {
                    let src = jstr(q, &["sourceURL"])?;
                    let sep = if src.contains('?') { '&' } else { '?' };
                    let mut f = Format::http(
                        &jstr(q, &["quality"]).unwrap_or_else(|| "src".into()),
                        &format!("{src}{sep}sig={sig}&token={}", enc(&value)),
                        "mp4",
                    );
                    f.height = jstr(q, &["quality"]).and_then(|h| h.parse().ok());
                    f.fps = jnum(q, &["frameRate"]);
                    Some(f)
                })
                .collect();
            if formats.is_empty() {
                return Err(ExtractError::unavailable("this Twitch clip has no playable files"));
            }
            let ts = jstr(c, &["createdAt"]).and_then(|t| unix_from_iso(&t));
            Ok(Extracted::Video(Media {
                id: jstr(c, &["id"]).unwrap_or_else(|| slug.clone()),
                title: jstr(c, &["title"]).unwrap_or_else(|| slug.clone()),
                extractor: "twitch:clips".into(),
                webpage_url: format!("https://clips.twitch.tv/{slug}"),
                uploader: jstr(c, &["broadcaster", "displayName"]),
                uploader_id: jstr(c, &["broadcaster", "login"]),
                duration: jnum(c, &["durationSeconds"]),
                view_count: jnum(c, &["viewCount"]).map(|x| x as u64),
                timestamp: ts,
                upload_date: ts.map(date_from_unix),
                thumbnail: jstr(c, &["thumbnailURL"]),
                formats,
                ..Default::default()
            }))
        }
        Target::Live(login) => {
            let d = gql(
                http,
                format!(
                    r#"{{ user(login: "{login}") {{ login displayName description stream {{ id title createdAt viewersCount previewImageURL(width: 1280, height: 720) }} }} streamPlaybackAccessToken(channelName: "{login}", {TOKEN_PARAMS}) {{ value signature }} }}"#
                ),
            )
            .await?;
            let u = &d["user"];
            if u.is_null() {
                return Err(ExtractError::unavailable(format!("there is no Twitch channel {login}")));
            }
            let s = &u["stream"];
            if s.is_null() {
                return Err(ExtractError::unavailable(format!("{login} is not live on Twitch right now")));
            }
            let (value, sig) = token(&d["streamPlaybackAccessToken"])?;
            let m3u8 = format!(
                "https://usher.ttvnw.net/api/channel/hls/{login}.m3u8?allow_source=true&allow_audio_only=true&fast_bread=true&player=twitchweb&playlist_include_framerate=true&sig={sig}&token={}",
                enc(&value)
            );
            let ts = jstr(s, &["createdAt"]).and_then(|t| unix_from_iso(&t));
            Ok(Extracted::Video(Media {
                id: jstr(s, &["id"]).unwrap_or_else(|| login.clone()),
                title: jstr(s, &["title"]).unwrap_or_else(|| format!("{login} live")),
                extractor: "twitch:stream".into(),
                webpage_url: format!("https://www.twitch.tv/{login}"),
                uploader: jstr(u, &["displayName"]),
                uploader_id: Some(login),
                description: jstr(u, &["description"]),
                timestamp: ts,
                upload_date: ts.map(date_from_unix),
                view_count: jnum(s, &["viewersCount"]).map(|x| x as u64),
                thumbnail: jstr(s, &["previewImageURL"]),
                is_live: Some(true),
                formats: vec![Format::hls("hls", &m3u8)],
                ..Default::default()
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{target, Target};

    #[test]
    fn targets() {
        assert_eq!(target("https://www.twitch.tv/videos/6528877"), Some(Target::Vod("6528877".into())));
        assert_eq!(target("http://www.twitch.tv/riotgames/v/6528877?t=5m10s"), Some(Target::Vod("6528877".into())));
        assert_eq!(target("http://player.twitch.tv/?t=5m10s&video=v6528877"), Some(Target::Vod("6528877".into())));
        assert_eq!(target("https://clips.twitch.tv/FaintLightGullWholeWheat"), Some(Target::Clip("FaintLightGullWholeWheat".into())));
        assert_eq!(target("https://www.twitch.tv/x/clip/Abc-Def_1"), Some(Target::Clip("Abc-Def_1".into())));
        assert_eq!(target("https://www.twitch.tv/Shroud"), Some(Target::Live("shroud".into())));
        assert_eq!(target("https://www.twitch.tv/directory"), None);
        assert_eq!(target("https://www.twitch.tv/x/clip/a\"b"), None);
    }

    #[test]
    fn more_targets() {
        assert_eq!(target("https://m.twitch.tv/beagsandjam/v/247478721"), Some(Target::Vod("247478721".into())));
        assert_eq!(target("https://www.twitch.tv/tangotek/schedule?vodID=1822395420"), Some(Target::Vod("1822395420".into())));
        assert_eq!(target("https://clips.twitch.tv/rflegendary/UninterestedBeeDAESuppy"), Some(Target::Clip("UninterestedBeeDAESuppy".into())));
        assert_eq!(target("https://clips.twitch.tv/embed?clip=InquisitiveBreakableYogurtJebaited"), Some(Target::Clip("InquisitiveBreakableYogurtJebaited".into())));
        assert_eq!(target("https://m.twitch.tv/clip/FaintLightGullWholeWheat"), Some(Target::Clip("FaintLightGullWholeWheat".into())));
        assert_eq!(target("https://www.twitch.tv/collections/o9zZer3IQBhTJw"), Some(Target::Collection("o9zZer3IQBhTJw".into())));
        assert_eq!(target("https://www.twitch.tv/spamfish/videos"), Some(Target::Videos("spamfish".into(), None, "TIME")));
        assert_eq!(target("https://www.twitch.tv/spamfish/videos?filter=all&sort=views"), Some(Target::Videos("spamfish".into(), None, "VIEWS")));
        assert_eq!(target("https://www.twitch.tv/spamfish/videos?filter=archives"), Some(Target::Videos("spamfish".into(), Some("ARCHIVE"), "TIME")));
        assert_eq!(target("https://www.twitch.tv/esl_csgo/videos?filter=uploads&sort=time"), Some(Target::Videos("esl_csgo".into(), Some("UPLOAD"), "TIME")));
        assert_eq!(target("https://m.twitch.tv/spamfish/videos/all"), Some(Target::Videos("spamfish".into(), None, "TIME")));
        assert_eq!(target("https://www.twitch.tv/vanillatv/clips?filter=clips&range=all"), Some(Target::Clips("vanillatv".into(), "ALL_TIME")));
        assert_eq!(target("https://www.twitch.tv/dota2ruhub/videos?filter=clips&range=7d"), Some(Target::Clips("dota2ruhub".into(), "LAST_WEEK")));
        assert_eq!(target("https://www.twitch.tv/monstercat/videos?filter=collections"), Some(Target::Collections("monstercat".into())));
        assert_eq!(target("http://www.twitch.tv/miracle_doto#profile-0"), Some(Target::Live("miracle_doto".into())));
        assert_eq!(super::entry_of("Clip", &serde_json::json!({"id": "1", "url": "https://clips.twitch.tv/X"})).map(|e| e.url).as_deref(), Some("https://clips.twitch.tv/X"));
        assert_eq!(super::entry_of("Video", &serde_json::json!({"id": "2"})).and_then(|e| e.id).as_deref(), Some("v2"));
    }
}
