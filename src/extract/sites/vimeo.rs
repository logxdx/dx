//! Vimeo (`vimeo.com/<id>`, `vimeo.com/<id>/<hash>`, channel/group/showcase links, `player.vimeo.com/video/<id>`):
//! a short-lived viewer token from vimeo.com, the video's player-config link from the API, then the player config's
//! HLS master (and progressive files when the owner allows them). An embed-only video is read straight from the player
//! config; pass `--referer` with the page that embeds it if Vimeo asks for one.

use crate::extract::util::{date_from_unix, host, jnum, jstr, path_parts, query_param, unix_from_iso, unsmuggle_referer};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle, Thumbnail};
use serde_json::Value;
use std::collections::BTreeMap;

pub fn matches(url: &str) -> bool {
    video_ref(url).is_some() || list_ref(url).is_some()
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
        if e.code == "NOT_FOUND" || e.code == "HTTP_FORBIDDEN" {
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

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    // An embed found by the generic extractor carries the page it was on: embed-only videos check it.
    let (url, embedder) = unsmuggle_referer(url);
    let url = url.as_str();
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
            Err(e) => match http.get_json(&player_cfg(), &[("Referer", embedder.as_deref().unwrap_or("https://vimeo.com/"))]).await {
                Ok(c) => (c, Value::Null),
                Err(_) => return Err(e),
            },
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
}
