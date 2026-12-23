//! Vimeo (`vimeo.com/<id>`, `vimeo.com/<id>/<hash>`, channel/group/showcase links, `player.vimeo.com/video/<id>`):
//! a short-lived viewer token from vimeo.com, the video's player-config link from the API, then the player config's
//! HLS master (and progressive files when the owner allows them). An embed-only video is read straight from the player
//! config; pass `--referer` with the page that embeds it if Vimeo asks for one.
//!
//! Lists through the API: showcases, channels, groups, a user's videos and likes, and the signed-in viewer's
//! watch-later list. Also live events (`vimeo.com/event/<id>`, their current or last stream), review links, on-demand
//! pages (the trailer; the feature needs a purchase), custom video links (`vimeo.com/<user>/<name>`) and Vimeo PRO
//! portfolios.

use crate::extract::util::{date_from_unix, host, jnum, jstr, path_parts, query_param, unix_from_iso, unsmuggle_referer};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle, Thumbnail};
use serde_json::Value;
use std::collections::BTreeMap;

pub fn matches(url: &str) -> bool {
    video_ref(url).is_some() || list_ref(url).is_some() || other_ref(url).is_some()
}

/// Pages that lead to a video or a list after a look.
#[derive(Debug, PartialEq)]
enum Other {
    /// A live event (`vimeo.com/event/<id>[/<unlisted hash>]`): its current or last stream.
    Event(String, Option<String>),
    /// A video-on-demand page (`vimeo.com/ondemand/<name>`): its trailer.
    Ondemand(String),
    /// A video under its custom link (`vimeo.com/<user>/<name>`).
    Vanity,
    /// A Vimeo PRO portfolio (`vimeopro.com/<user>/<project>[/video/<id>]`).
    Pro(Option<String>),
    /// A showcase under its custom link (`vimeo.com/showcase/<name>`).
    ShowcaseName,
}

/// A user's pages that are not videos.
const USER_PAGES: &[&str] = &[
    "videos", "likes", "albums", "showcases", "channels", "groups", "following", "followers", "collections", "about", "shorts",
    "review", "portfolio", "appearances", "events", "vod", "projects", "folders", "stats", "settings",
];

fn other_ref(url: &str) -> Option<Other> {
    let h = host(url);
    let p = path_parts(url);
    let p: Vec<&str> = p.iter().map(String::as_str).collect();
    let num = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
    let hash = |s: &str| s.len() == 10 && s.chars().all(|c| c.is_ascii_hexdigit());
    let name = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if h == "vimeopro.com" {
        return match p.as_slice() {
            [_, _, "video", id] if num(id) => Some(Other::Pro(Some(id.to_string()))),
            [u, project] if name(u) && name(project) => Some(Other::Pro(None)),
            _ => None,
        };
    }
    if h != "vimeo.com" || video_ref(url).is_some() || list_ref(url).is_some() {
        return None;
    }
    match p.as_slice() {
        ["event", id, rest @ ..] if num(id) => match rest {
            [] | ["embed"] | ["embed", "interaction"] => Some(Other::Event(id.to_string(), None)),
            [hh] | ["embed", hh] if hash(hh) => Some(Other::Event(id.to_string(), Some(hh.to_string()))),
            _ => None,
        },
        ["ondemand", n] if name(n) => Some(Other::Ondemand(n.to_string())),
        ["showcase", n] if name(n) && !num(n) => Some(Other::ShowcaseName),
        [user, slug] if name(user) && name(slug) && !RESERVED.contains(user) && !USER_PAGES.contains(slug) && !num(user) => Some(Other::Vanity),
        _ => None,
    }
}

const RESERVED: &[&str] = &[
    "features", "upgrade", "watch", "log_in", "join", "solutions", "enterprise", "pricing", "about", "blog", "help",
    "categories", "channels", "groups", "album", "showcase", "search", "settings", "upload", "home", "manage", "ott",
    "stock", "create", "live", "event", "watchlater", "explore", "for-hire", "partners", "jobs", "legal", "terms",
    "privacy", "cookie_policy", "site_map", "integrations", "professionals", "business", "plus", "pro", "premium",
    "starter", "standard", "advanced", "api", "apps", "user", "ondemand", "tv", "_next", "people", "videoschool",
];

/// A showcase, channel or user, as (API path of its videos, API path of its name, page link).
fn list_ref(url: &str) -> Option<(String, String, String)> {
    if host(url) != "vimeo.com" || video_ref(url).is_some() {
        return None;
    }
    let p = path_parts(url);
    let p: Vec<&str> = p.iter().map(String::as_str).collect();
    let ok = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    match p.as_slice() {
        ["showcase" | "album", id, ..] if id.chars().all(|c| c.is_ascii_digit()) => {
            Some((format!("albums/{id}/videos"), format!("albums/{id}"), format!("https://vimeo.com/showcase/{id}")))
        }
        ["channels", name] | ["channels", name, "videos"] if ok(name) => {
            Some((format!("channels/{name}/videos"), format!("channels/{name}"), format!("https://vimeo.com/channels/{name}")))
        }
        ["groups", name] | ["groups", name, "videos"] if ok(name) => {
            Some((format!("groups/{name}/videos"), format!("groups/{name}"), format!("https://vimeo.com/groups/{name}")))
        }
        // The signed-in viewer's own list (needs --cookies).
        ["watchlater"] => Some(("me/watchlater".into(), "me".into(), "https://vimeo.com/watchlater".into())),
        [user, "likes"] if ok(user) && !RESERVED.contains(user) => {
            Some((format!("users/{user}/likes"), format!("users/{user}"), format!("https://vimeo.com/{user}/likes")))
        }
        [user] | [user, "videos"] if ok(user) && !user.chars().all(|c| c.is_ascii_digit()) && !RESERVED.contains(user) => {
            Some((format!("users/{user}/videos"), format!("users/{user}"), format!("https://vimeo.com/{user}")))
        }
        _ => None,
    }
}

async fn viewer_jwt(http: &Http) -> Result<String> {
    let viewer = http.get_json("https://vimeo.com/_next/viewer", &[("Accept", "application/json")]).await?;
    jstr(&viewer, &["jwt"]).ok_or_else(|| ExtractError::parse("Vimeo gave no viewer token"))
}

/// The videos of a showcase, channel or user, through the API (at most 5000).
async fn extract_list(http: &Http, url: &str) -> Result<Extracted> {
    let (videos, info, page) = list_ref(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let auth = format!("jwt {}", viewer_jwt(http).await?);
    let h = [("Authorization", auth.as_str()), ("Accept", "application/vnd.vimeo.*+json; version=3.4.10")];
    let meta = http.get_json(&format!("https://api.vimeo.com/{info}?fields=name,user.name"), &h).await.map_err(|e| {
        if info == "me" {
            ExtractError::login("Vimeo: the watch-later list needs a signed-in session (--cookies)")
        } else if e.code == "NOT_FOUND" || e.code == "HTTP_FORBIDDEN" {
            ExtractError::unavailable("Vimeo: not found, or private (a password-protected showcase needs a browser session: --cookies)")
        } else {
            e
        }
    })?;
    let mut entries = Vec::new();
    let mut next = Some(format!("/{videos}?fields=uri,name,duration,link,user.name&per_page=100"));
    while let Some(path) = next.take() {
        let d = http.get_json(&format!("https://api.vimeo.com{path}"), &h).await?;
        for v in d["data"].as_array().into_iter().flatten() {
            let Some(id) = jstr(v, &["uri"]).and_then(|u| u.rsplit('/').next().map(str::to_string)) else { continue };
            entries.push(crate::extract::Entry {
                url: jstr(v, &["link"]).filter(|l| l.contains("vimeo.com/")).unwrap_or_else(|| format!("https://vimeo.com/{id}")),
                id: Some(id),
                title: jstr(v, &["name"]),
                duration: jnum(v, &["duration"]),
                uploader: jstr(v, &["user", "name"]),
            });
        }
        next = jstr(&d, &["paging", "next"]).filter(|_| entries.len() < 5000);
    }
    let id = page.rsplit('/').next().unwrap_or_default().to_string();
    Ok(Extracted::Playlist(crate::extract::Playlist {
        title: jstr(&meta, &["name"]).unwrap_or_else(|| id.clone()),
        id,
        extractor: "vimeo:playlist".into(),
        webpage_url: page,
        uploader: jstr(&meta, &["user", "name"]),
        entries,
    }))
}

/// The video id and the unlisted hash, if any.
fn video_ref(url: &str) -> Option<(String, Option<String>)> {
    let h = host(url);
    if !(h == "vimeo.com" || h == "player.vimeo.com") {
        return None;
    }
    let p = path_parts(url);
    let digits = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
    let hash = |s: &str| s.len() >= 8 && s.chars().all(|c| c.is_ascii_hexdigit());
    match p.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        // The old Flash player: `moogaloop.swf?clip_id=<id>`.
        ["moogaloop.swf"] => return query_param(url, "clip_id").filter(|c| digits(c)).map(|c| (c, None)),
        // A review link: `/<user>/review/<id>/<hash>`.
        [_, "review", id, hh] if digits(id) && hash(hh) => return Some((id.to_string(), Some(hh.to_string()))),
        // A video of a live event, or a bought/rented on-demand video.
        ["event", _, "videos", id] | ["ondemand", _, id] if digits(id) => return Some((id.to_string(), None)),
        ["event" | "ondemand", ..] => return None,
        _ => {}
    }
    // `showcase/<showcase id>/video/<id>`: the number after `showcase` is not the video.
    let skip = if matches!(p.first().map(String::as_str), Some("showcase" | "album")) { 2 } else { 0 };
    let i = p.iter().skip(skip).position(|s| s.len() >= 5 && s.chars().all(|c| c.is_ascii_digit()))? + skip;
    if h == "vimeo.com" && i > 0 && !matches!(p[0].as_str(), "channels" | "groups" | "album" | "showcase" | "video") {
        return None;
    }
    let hash = query_param(url, "h").or_else(|| {
        p.get(i + 1).filter(|s| s.len() >= 8 && s.chars().all(|c| c.is_ascii_hexdigit())).cloned()
    });
    Some((p[i].clone(), hash))
}

async fn config_url_from_api(http: &Http, id: &str, hash: Option<&str>) -> Result<(String, Value)> {
    let jwt = viewer_jwt(http).await?;
    let key = match hash {
        Some(h) => format!("{id}:{h}"),
        None => id.to_string(),
    };
    let api = format!(
        "https://api.vimeo.com/videos/{key}?fields=config_url,name,description,duration,created_time,link,user.name,user.link,stats.plays,metadata.connections.likes.total,tags.name"
    );
    let auth = format!("jwt {jwt}");
    let v = http
        .get_json(&api, &[("Authorization", &auth), ("Accept", "application/vnd.vimeo.*+json; version=3.4.10")])
        .await?;
    let cfg = jstr(&v, &["config_url"]).ok_or_else(|| ExtractError::login("Vimeo gives this video only to signed-in viewers (pass --cookies)"))?;
    Ok((cfg, v))
}

/// Live events, on-demand pages, custom links and PRO portfolios: the video or list they lead to.
async fn extract_other(http: &Http, url: &str, kind: Other) -> Result<Extracted> {
    let num_re = |re: &str, html: &str| regex::Regex::new(re).ok().and_then(|r| r.captures(html).map(|c| c[1].to_string()));
    match kind {
        Other::Event(id, hash) => {
            let auth = format!("jwt {}", viewer_jwt(http).await?);
            let key = match &hash {
                Some(h) => format!("{id}:{h}"),
                None => id.clone(),
            };
            let api = format!(
                "https://api.vimeo.com/live_events/{key}?fields=stream_privacy.view,clip_to_play.uri,clip_to_play.live.status,streamable_clip.uri,schedule.start_time&clip_to_play_id=0"
            );
            let (status, ev) = http.get_json_status(&api, &[("Authorization", &auth), ("Accept", "application/vnd.vimeo.*+json;version=3.4.9")]).await?;
            if status >= 400 {
                return Err(match ev["error_code"].as_i64() {
                    Some(2204) => ExtractError::login("Vimeo: this event is password-protected"),
                    Some(3200) => ExtractError::unavailable("Vimeo: this event plays only where it is embedded (pass --referer with that page)"),
                    _ => ExtractError::unavailable(format!("Vimeo: {}", jstr(&ev, &["error"]).unwrap_or_else(|| "event not found".into()))),
                });
            }
            let view = jstr(&ev, &["stream_privacy", "view"]).unwrap_or_default();
            if view == "nobody" {
                return Err(ExtractError::unavailable("Vimeo: this event has not been made available to anyone"));
            }
            let clip = jstr(&ev, &["clip_to_play", "uri"]).or_else(|| jstr(&ev, &["streamable_clip", "uri"]));
            let Some(clip) = clip.and_then(|c| c.strip_prefix("/videos/").map(str::to_string)) else {
                let when = jstr(&ev, &["schedule", "start_time"]).map(|t| format!(" (scheduled for {t})")).unwrap_or_default();
                return Err(ExtractError::unavailable(format!("Vimeo: this event has no stream yet{when}")));
            };
            let (vid, vhash) = clip.split_once(':').map(|(a, b)| (a.to_string(), Some(b.to_string()))).unwrap_or((clip.clone(), None));
            let to = match (&vhash, view.as_str()) {
                (_, "embed_only") => crate::extract::util::smuggle_referer(&format!("https://player.vimeo.com/video/{vid}"), &format!("https://vimeo.com/event/{id}/embed")),
                (Some(h), _) => format!("https://vimeo.com/{vid}/{h}"),
                (None, _) => format!("https://vimeo.com/{vid}"),
            };
            Ok(Extracted::Url { url: to })
        }
        Other::Ondemand(name) => {
            let (final_url, html) = http.get_text(&format!("https://vimeo.com/ondemand/{name}"), &[]).await?;
            if final_url.trim_end_matches('/').ends_with("/ondemand/ended") {
                return Err(ExtractError::unavailable("Vimeo: this on-demand title is no longer offered"));
            }
            // The free trailer; the feature itself is for viewers who bought or rented it.
            let trailer = num_re(r#""trailer"\s*:\s*\{[^}]*?"(?:id|clip_id)"\s*:\s*"?(\d+)"#, &html)
                .or_else(|| num_re(r"player\.vimeo\.com/video/(\d+)", &html))
                .or_else(|| num_re(r#"vimeo\.com/ondemand/[\w-]+/(\d+)"#, &html));
            match trailer {
                Some(v) => Ok(Extracted::Url { url: format!("https://vimeo.com/{v}") }),
                None => Err(ExtractError::login("Vimeo: this on-demand title plays only for viewers who bought or rented it (--cookies)")),
            }
        }
        Other::Vanity => {
            let (to, _, _) = http.probe(url, &[]).await?;
            if video_ref(&to).is_some() {
                return extract_video(http, &to, None).await;
            }
            let (_, html) = http.get_text(url, &[]).await?;
            match num_re(r#""clip_id"\s*:\s*(\d+)"#, &html).or_else(|| num_re(r#"<meta property="og:url" content="https://vimeo\.com/(\d+)"#, &html)) {
                Some(v) => extract_video(http, &format!("https://vimeo.com/{v}"), None).await,
                None => Err(ExtractError::unsupported(url)),
            }
        }
        Other::Pro(Some(id)) => Ok(Extracted::Url { url: crate::extract::util::smuggle_referer(&format!("https://player.vimeo.com/video/{id}"), url) }),
        Other::Pro(None) => {
            let (_, html) = http.get_text(url, &[]).await?;
            let re = regex::Regex::new(r#"player\.vimeo\.com/video/(\d+)(?:\?h=([0-9a-f]+))?"#).unwrap();
            let c = re.captures(&html).ok_or_else(|| ExtractError::unavailable("Vimeo PRO: this portfolio shows no video (removed, or password-protected)"))?;
            let link = match c.get(2) {
                Some(h) => format!("https://player.vimeo.com/video/{}?h={}", &c[1], h.as_str()),
                None => format!("https://player.vimeo.com/video/{}", &c[1]),
            };
            Ok(Extracted::Url { url: crate::extract::util::smuggle_referer(&link, url) })
        }
        Other::ShowcaseName => {
            let (_, html) = http.get_text(url, &[]).await?;
            let id = num_re(r"showcase/(\d{5,})", &html).ok_or_else(|| ExtractError::unavailable("Vimeo: no such showcase"))?;
            extract_list(http, &format!("https://vimeo.com/showcase/{id}")).await
        }
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    // An embed found by the generic extractor carries the page it was on: embed-only videos check it.
    let (url, embedder) = unsmuggle_referer(url);
    let url = url.as_str();
    if let Some(k) = other_ref(url) {
        return extract_other(http, url, k).await;
    }
    extract_video(http, url, embedder).await
}

/// The inline `window.playerConfig` of a player page, when it holds the files.
fn inline_player_config(html: &str) -> Option<Value> {
    let at = html.find("window.playerConfig")?;
    let rest = &html[at..];
    let start = rest.find('{')?;
    let cfg = serde_json::Deserializer::from_str(&rest[start..]).into_iter::<Value>().next()?.ok()?;
    cfg["request"]["files"].is_object().then_some(cfg)
}

async fn extract_video(http: &Http, url: &str, embedder: Option<String>) -> Result<Extracted> {
    if video_ref(url).is_none() && list_ref(url).is_some() {
        return extract_list(http, url).await;
    }
    let (id, hash) = video_ref(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let player_cfg = || {
        let mut u = format!("https://player.vimeo.com/video/{id}/config");
        if let Some(h) = &hash {
            u += &format!("?h={h}");
        }
        u
    };
    // Found embedded in a page: the player config as that page loads it (embed-only videos check the Referer).
    let embedded = match &embedder {
        Some(r) => http.get_json(&player_cfg(), &[("Referer", r)]).await.ok().filter(|c| c["request"]["files"].is_object()),
        None => None,
    };
    let (config, api) = match embedded {
        Some(c) => (c, Value::Null),
        None => match config_url_from_api(http, &id, hash.as_deref()).await {
            Ok((cfg_url, api)) => (http.get_json(&cfg_url, &[]).await?, api),
            // An embed-only or private-link video: the player config, as the embedding page would load it.
            Err(e) => {
                let referer = embedder.as_deref().unwrap_or("https://vimeo.com/");
                match http.get_json(&player_cfg(), &[("Referer", referer)]).await {
                    Ok(c) => (c, Value::Null),
                    // Vimeo now refuses both the API and `/config` for many embed-only videos; the player page itself
                    // (as the embedding page loads it) still carries the config inline.
                    Err(_) => {
                        let mut page = format!("https://player.vimeo.com/video/{id}");
                        if let Some(h) = &hash {
                            page += &format!("?h={h}");
                        }
                        match http.get_text(&page, &[("Referer", referer)]).await.ok().and_then(|(_, html)| inline_player_config(&html)) {
                            Some(c) => (c, Value::Null),
                            None => return Err(e),
                        }
                    }
                }
            }
        },
    };
    let video = &config["video"];
    let files = if video.get("files").is_some() { &video["files"] } else { &config["request"]["files"] };
    let mut formats = Vec::new();
    for kind in ["hls", "dash"] {
        let cdns = &files[kind]["cdns"];
        let default = jstr(&files[kind], &["default_cdn"]);
        let pick = default
            .and_then(|d| jstr(cdns, &[&d, "url"]))
            .or_else(|| cdns.as_object().and_then(|m| m.values().find_map(|c| jstr(c, &["url"]))));
        if let Some(u) = pick {
            if kind == "hls" {
                formats.push(Format::hls("hls", &u));
            } else if formats.is_empty() {
                // Vimeo's DASH link is its own JSON; its `.mpd` twin is standard DASH.
                formats.push(Format::dash("dash", &u.replace("/master.json", "/master.mpd").replace("/playlist.json", "/playlist.mpd")));
            }
        }
    }
    for p in files["progressive"].as_array().into_iter().flatten() {
        let Some(u) = jstr(p, &["url"]) else { continue };
        let mut f = Format::http(&format!("http-{}", jstr(p, &["quality"]).unwrap_or_default()), &u, "mp4");
        f.width = jnum(p, &["width"]).map(|x| x as u32);
        f.height = jnum(p, &["height"]).map(|x| x as u32);
        f.fps = jnum(p, &["fps"]);
        formats.push(f);
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable(
            "Vimeo returned no streams for this video (private, removed, or embed-only: pass --referer with the page that embeds it)",
        ));
    }
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for t in config["request"]["text_tracks"].as_array().into_iter().flatten() {
        let (Some(lang), Some(u)) = (jstr(t, &["lang"]), jstr(t, &["url"])) else { continue };
        let u = if u.starts_with('/') { format!("https://vimeo.com{u}") } else { u };
        subtitles.entry(lang).or_default().push(Subtitle { url: u, ext: "vtt".into(), name: jstr(t, &["label"]) });
    }
    let thumbnails: Vec<Thumbnail> = video["thumbs"]
        .as_object()
        .map(|m| {
            let mut v: Vec<Thumbnail> = m
                .iter()
                .filter(|(k, _)| k.chars().all(|c| c.is_ascii_digit()))
                .filter_map(|(k, u)| Some(Thumbnail { url: u.as_str()?.to_string(), width: k.parse().ok(), height: None }))
                .collect();
            v.sort_by_key(|t| t.width.unwrap_or(0));
            v
        })
        .unwrap_or_default();
    let ts = jstr(&api, &["created_time"]).and_then(|t| unix_from_iso(&t));
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(video, &["title"]).or_else(|| jstr(&api, &["name"])).unwrap_or_else(|| id.clone()),
        extractor: "vimeo".into(),
        webpage_url: jstr(&api, &["link"]).or_else(|| jstr(video, &["share_url"])).unwrap_or_else(|| format!("https://vimeo.com/{id}")),
        uploader: jstr(video, &["owner", "name"]).or_else(|| jstr(&api, &["user", "name"])),
        uploader_id: jstr(video, &["owner", "url"]).or_else(|| jstr(&api, &["user", "link"])).and_then(|u| u.rsplit('/').next().map(str::to_string)),
        duration: jnum(video, &["duration"]).or_else(|| jnum(&api, &["duration"])),
        description: jstr(&api, &["description"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        view_count: jnum(&api, &["stats", "plays"]).map(|x| x as u64),
        like_count: jnum(&api, &["metadata", "connections", "likes", "total"]).map(|x| x as u64),
        tags: api["tags"].as_array().map(|a| a.iter().filter_map(|t| jstr(t, &["name"])).collect()).unwrap_or_default(),
        thumbnail: thumbnails.last().map(|t| t.url.clone()),
        thumbnails,
        is_live: jstr(video, &["live_event", "status"]).map(|s| s == "started"),
        formats,
        subtitles,
        http_headers: [("Referer".to_string(), "https://player.vimeo.com/".to_string())].into(),
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn refs() {
        assert_eq!(super::video_ref("http://vimeo.com/56015672#at=0"), Some(("56015672".into(), None)));
        assert_eq!(super::video_ref("https://player.vimeo.com/video/54469442?h=abcdef1234"), Some(("54469442".into(), Some("abcdef1234".into()))));
        assert_eq!(super::video_ref("https://vimeo.com/channels/keypeele/75629013"), Some(("75629013".into(), None)));
        assert_eq!(super::video_ref("https://vimeo.com/123456789/0a1b2c3d4e"), Some(("123456789".into(), Some("0a1b2c3d4e".into()))));
        assert_eq!(super::video_ref("https://vimeo.com/user12345678"), None);
        assert_eq!(super::video_ref("https://vimeo.com/showcase/3253534/video/119195465"), Some(("119195465".into(), None)));
        assert_eq!(super::video_ref("https://vimeo.com/showcase/3253534"), None);
        let l = |u: &str| super::list_ref(u).map(|(v, _, _)| v);
        assert_eq!(l("https://vimeo.com/showcase/3253534").as_deref(), Some("albums/3253534/videos"));
        assert_eq!(l("https://vimeo.com/album/2632481").as_deref(), Some("albums/2632481/videos"));
        assert_eq!(l("https://vimeo.com/channels/tributes").as_deref(), Some("channels/tributes/videos"));
        assert_eq!(l("https://vimeo.com/user20132939/videos").as_deref(), Some("users/user20132939/videos"));
        assert_eq!(l("https://vimeo.com/showcase/3253534/video/119195465"), None);
        assert_eq!(l("https://vimeo.com/features"), None);
        assert_eq!(l("https://vimeo.com/56015672"), None);
    }

    #[test]
    fn inline_config_of_a_player_page() {
        let page = r#"<script>window.playerConfig = {"request":{"files":{"hls":{"cdns":{"a":{"url":"https://v/m.m3u8"}},"default_cdn":"a"}}},"video":{"id":1,"title":"T {x}"}}; var y = 2;</script>"#;
        let c = super::inline_player_config(page).unwrap();
        assert_eq!(c["video"]["title"], "T {x}");
        assert!(super::inline_player_config(r#"<script>window.playerConfig = {"request":{}};</script>"#).is_none());
        assert!(super::inline_player_config("<html></html>").is_none());
    }

    #[test]
    fn more_refs() {
        use super::{list_ref, other_ref, video_ref, Other};
        let v = |u: &str| video_ref(u);
        assert_eq!(v("http://vimeo.com/moogaloop.swf?clip_id=2539741"), Some(("2539741".into(), None)));
        assert_eq!(v("https://vimeo.com/user170863801/review/996447483/a316d6ed8d"), Some(("996447483".into(), Some("a316d6ed8d".into()))));
        assert_eq!(v("https://vimeo.com/event/4753126/videos/1046153257"), Some(("1046153257".into(), None)));
        assert_eq!(v("https://vimeo.com/event/595460/videos/498149131/"), Some(("498149131".into(), None)));
        assert_eq!(v("https://vimeo.com/ondemand/36938/126682985"), Some(("126682985".into(), None)));
        assert_eq!(v("https://vimeo.com/ondemand/thelastcolony/150274832"), Some(("150274832".into(), None)));
        assert_eq!(v("https://vimeo.com/event/5116195"), None);
        assert_eq!(v("https://vimeo.com/groups/travelhd/videos/22439234"), Some(("22439234".into(), None)));
        let l = |u: &str| list_ref(u).map(|(v, _, _)| v);
        assert_eq!(l("https://vimeo.com/groups/meetup").as_deref(), Some("groups/meetup/videos"));
        assert_eq!(l("https://vimeo.com/user755559/likes/").as_deref(), Some("users/user755559/likes"));
        assert_eq!(l("https://vimeo.com/stormlapse/likes").as_deref(), Some("users/stormlapse/likes"));
        assert_eq!(l("https://vimeo.com/watchlater").as_deref(), Some("me/watchlater"));
        assert_eq!(l("https://vimeo.com/showcase/10677689/embed").as_deref(), Some("albums/10677689/videos"));
        assert_eq!(l("https://vimeo.com/showcase/11803104/embed2").as_deref(), Some("albums/11803104/videos"));
        let o = |u: &str| other_ref(u);
        assert_eq!(o("https://vimeo.com/event/5116195"), Some(Other::Event("5116195".into(), None)));
        assert_eq!(o("https://vimeo.com/event/5034253/embed"), Some(Other::Event("5034253".into(), None)));
        assert_eq!(o("https://vimeo.com/event/4259978/3db517c479"), Some(Other::Event("4259978".into(), Some("3db517c479".into()))));
        assert_eq!(o("https://vimeo.com/event/5097437/embed/interaction?muted=1"), Some(Other::Event("5097437".into(), None)));
        assert_eq!(o("https://vimeo.com/event/4606123/embed/358d60ce2e"), Some(Other::Event("4606123".into(), Some("358d60ce2e".into()))));
        assert_eq!(o("https://vimeo.com/ondemand/20704"), Some(Other::Ondemand("20704".into())));
        assert_eq!(o("https://vimeo.com/ondemand/nazmaalik"), Some(Other::Ondemand("nazmaalik".into())));
        assert_eq!(o("https://vimeo.com/user26785108/newspiritualguide"), Some(Other::Vanity));
        assert_eq!(o("https://vimeo.com/showcase/BethelTally-Homegoing-Services"), Some(Other::ShowcaseName));
        assert_eq!(o("http://vimeopro.com/openstreetmapus/state-of-the-map-us-2013/video/68093876"), Some(Other::Pro(Some("68093876".into()))));
        assert_eq!(o("https://vimeopro.com/cadfem/simulation-conference-mechanische-systeme-in-perfektion"), Some(Other::Pro(None)));
        assert_eq!(o("https://vimeo.com/nkistudio/videos"), None);
        assert_eq!(o("https://vimeo.com/56015672"), None);
        assert_eq!(o("https://vimeo.com/channels/tributes"), None);
    }
}
