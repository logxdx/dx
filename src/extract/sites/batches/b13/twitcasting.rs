//! TwitCasting: recorded broadcasts (`twitcasting.tv/<user>/movie/<n>`, `/twplayer/<n>`: the page's movie playlist,
//! one HLS stream or several parts), a user's current broadcast (`twitcasting.tv/<user>`: the stream server's HLS
//! renditions; the low-latency WebSocket fMP4 streams yt-dlp can also read are left out) and a user's broadcast
//! history (`/<user>/show`, `/<user>/archive`). Most recordings now need a signed-in session (`--cookies`); a
//! password-protected one answers LOGIN_REQUIRED (dx has no `--video-password`).

use super::common::{cap, clean_html, element_by_id, item_link, search, split_item};
use crate::extract::util::{base64_decode, html_unescape, jnum, jstr, meta, parse_duration, url_join};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;

const ORIGIN: &str = "https://twitcasting.tv";

enum Kind {
    Movie(String, String),
    User(String),
    Live(String),
}

fn kind(url: &str) -> Option<Kind> {
    let url = split_item(url).0;
    let host = r"^https?://(?:[^/?#]+\.)?twitcasting\.tv/";
    if let Some(c) = crate::extract::util::regex_cached(&format!(r"{host}([^/?#]+)/(?:movie|twplayer)/(\d+)")).ok()?.captures(&url) {
        return Some(Kind::Movie(c[1].to_string(), c[2].to_string()));
    }
    if let Some(u) = cap(&format!(r"{host}([^/?#]+)/(?:show|archive)/?(?:[#?]|$)"), &url, "") {
        return Some(Kind::User(u));
    }
    cap(&format!(r"{host}([^/?#]+)/?(?:[#?]|$)"), &url, "").map(Kind::Live)
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn m3u8_headers(f: Format) -> Format {
    f.header("Origin", ORIGIN).header("Referer", "https://twitcasting.tv/")
}

/// `data-movie-playlist`: JSON, or else reversed base64 of it.
fn movie_playlist(page: &str) -> Option<Vec<Value>> {
    let raw = html_unescape(&search(page, &[r#"data-movie-playlist='([^']+?)'"#])?);
    let v: Value = serde_json::from_str(&raw).ok().or_else(|| {
        let rev: String = raw.chars().rev().collect();
        serde_json::from_slice(&base64_decode(&rev)?).ok()
    })?;
    v.get("2")?.as_array().cloned()
}

/// A `Mon, 02 Jan 2006 15:04:05 +0900` date as Unix time.
fn rfc2822(s: &str) -> Option<i64> {
    let c = crate::extract::util::regex_cached(r"(\d{1,2}) (\w{3}) (\d{4}) (\d{2}):(\d{2}):(\d{2}) ([+-])(\d{2})(\d{2})").ok()?.captures(s)?;
    let months = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let m = months.iter().position(|x| *x == &c[2])? + 1;
    let iso = format!("{}-{m:02}-{:0>2}T{}:{}:{}{}{}:{}", &c[3], &c[1], &c[4], &c[5], &c[6], &c[7], &c[8], &c[9]);
    crate::extract::util::unix_from_iso(&iso)
}

async fn movie(http: &Http, url: &str, user: &str, id: &str) -> Result<Extracted> {
    let page_url = format!("https://twitcasting.tv/{user}/movie/{id}");
    let (_, page) = http.get_text(&page_url, &[]).await?;
    if crate::extract::util::regex_cached(r#"<form\s+method="POST">\s*<input\s+[^>]+?name="password""#).unwrap().is_match(&page) {
        return Err(ExtractError::login("TwitCasting: this broadcast is protected by a password, which dx can't send (no --video-password)"));
    }
    let title = element_by_id(&page, "movietitle")
        .map(|t| clean_html(&t))
        .filter(|t| !t.is_empty())
        .or_else(|| meta(&page, &["og:title", "twitter:title"]))
        .unwrap_or_else(|| id.to_string());
    let playlist = movie_playlist(&page).unwrap_or_default();
    let description = element_by_id(&page, "authorcomment")
        .map(|d| clean_html(&d))
        .filter(|d| !d.is_empty())
        .or_else(|| meta(&page, &["description", "og:description", "twitter:description"]));
    let duration = Some(playlist.iter().filter_map(|p| jnum(p, &["duration"])).sum::<f64>() / 1000.0).filter(|d| *d > 0.0).or_else(|| {
        let raw = search(&page, &[r#"(?s)class="tw-player-duration-time"[^>]*>(.*?)</"#])?;
        parse_duration(clean_html(&raw).trim())
    });
    let views = search(&page, &[r"Total\s*:\s*Views\s*([\d,]+)", r"総視聴者\s*:\s*([\d,]+)\s*</"]).and_then(|v| v.replace(',', "").parse().ok());
    let ts = search(&page, &[r#"data-toggle="true"[^>]+datetime="([^"]+)""#]).and_then(|d| rfc2822(&d));
    let is_live = ["is-onlive=\"true\"", "live-type=\"live\"", "status=\"online\""].iter().any(|x| page.contains(&format!("data-{x}")));
    let thumb = playlist.first().and_then(|p| jstr(p, &["thumbnailUrl"])).or_else(|| meta(&page, &["og:image"]));
    let base = Media {
        id: id.to_string(),
        title: title.clone(),
        extractor: "TwitCasting".into(),
        webpage_url: page_url.clone(),
        uploader_id: Some(user.to_string()),
        description,
        duration,
        view_count: views,
        timestamp: ts,
        upload_date: ts.map(crate::extract::util::date_from_unix),
        thumbnail: thumb,
        is_live: Some(is_live),
        ..Default::default()
    };
    if is_live {
        return live_formats(http, user, base).await;
    }
    let mut m3u8s: Vec<String> = search(&page, &[r#"data-movie-url=["']([^"']+)["']"#]).map(|u| vec![html_unescape(&u)]).unwrap_or_default();
    if m3u8s.is_empty() {
        m3u8s = playlist.iter().filter_map(|p| jstr(p, &["source", "url"])).collect();
    }
    if m3u8s.is_empty() {
        if page.contains("tw-player-empty-message") {
            let why = search(&page, &[r#"(?s)class="tw-player-empty-message"[^>]*>(.*?)</div>"#]).map(|w| clean_html(&w)).unwrap_or_default();
            return Err(ExtractError::login(format!("TwitCasting: {} (pass --cookies from a signed-in session)", if why.is_empty() { "this recording can't be watched as a guest" } else { &why })));
        }
        return Err(ExtractError::unavailable("TwitCasting: no stream for this broadcast"));
    }
    let one = |u: &str, id: String, title: String| Media {
        id,
        title,
        formats: vec![m3u8_headers(Format::hls("hls", &url_join(&page_url, u)))],
        http_headers: [("Origin".to_string(), ORIGIN.to_string()), ("Referer".to_string(), "https://twitcasting.tv/".to_string())].into(),
        ..base.clone()
    };
    if m3u8s.len() == 1 {
        return Ok(Extracted::Video(one(&m3u8s[0], id.to_string(), title)));
    }
    if let Some(n) = split_item(url).1.and_then(|n| n.parse::<usize>().ok()) {
        let u = m3u8s.get(n).ok_or_else(|| ExtractError::unavailable(format!("TwitCasting: this broadcast has no part {n}")))?;
        return Ok(Extracted::Video(Media { webpage_url: item_link(&page_url, &n.to_string()), ..one(u, format!("{id}-{n}"), format!("{title} (part {})", n + 1)) }));
    }
    Ok(Extracted::Playlist(Playlist {
        id: id.to_string(),
        title: title.clone(),
        extractor: "TwitCasting".into(),
        webpage_url: page_url.clone(),
        uploader: None,
        entries: (0..m3u8s.len())
            .map(|n| Entry { url: item_link(&page_url, &n.to_string()), id: Some(format!("{id}-{n}")), title: Some(format!("{title} (part {})", n + 1)), ..Default::default() })
            .collect(),
    }))
}

/// The stream server's HLS renditions of `user`'s current broadcast (low, medium, high).
async fn live_formats(http: &Http, user: &str, mut m: Media) -> Result<Extracted> {
    let api = format!("https://twitcasting.tv/streamserver.php?target={}&mode=client&player=pc_web", crate::extract::util::enc(user));
    let s = http.get_json(&api, &[]).await?;
    let order = ["low", "medium", "high"];
    for (q, u) in s["tc-hls"]["streams"].as_object().into_iter().flatten() {
        let Some(u) = u.as_str().filter(|u| u.starts_with("http")) else { continue };
        let mut f = m3u8_headers(Format::hls(&format!("hls-{q}"), u));
        f.preference = order.iter().position(|x| x == q).map(|p| p as i32);
        m.formats.push(f);
    }
    if m.formats.is_empty() {
        return Err(ExtractError::login("TwitCasting: no stream for guests (members-only or password-protected broadcast; pass --cookies)"));
    }
    m.is_live = Some(true);
    m.http_headers = [("Origin".to_string(), ORIGIN.to_string()), ("Referer".to_string(), "https://twitcasting.tv/".to_string())].into();
    Ok(Extracted::Video(m))
}

async fn live(http: &Http, user: &str) -> Result<Extracted> {
    let check = format!("https://frontendapi.twitcasting.tv/watch/user/{}", crate::extract::util::enc(user));
    let is_live = match http.post_form(&check, &[], &[]).await {
        Ok(t) => serde_json::from_str::<Value>(&t).ok().and_then(|v| v["is_live"].as_bool()),
        Err(_) => None,
    };
    if is_live == Some(false) {
        return Err(ExtractError::unavailable(format!("TwitCasting: {user} is not live (their past broadcasts: https://twitcasting.tv/{user}/show)")));
    }
    // The history page lists the current broadcast first (password-protected and members-only ones too).
    let (_, page) = http.get_text(&format!("https://twitcasting.tv/{user}/show/"), &[]).await?;
    let badge = crate::extract::util::regex_cached(r#"(?s)<span\s*class="tw-movie-thumbnail2-badge"\s*data-status="live">\s*LIVE"#).unwrap().is_match(&page);
    let current = search(&page, &[r#"(?s)<a\s+class="tw-movie-thumbnail2"\s+href="/[^/"]+/movie/(\d+)""#]);
    match current {
        Some(id) if is_live == Some(true) || badge => Ok(Extracted::Url { url: format!("https://twitcasting.tv/{user}/movie/{id}") }),
        _ => Err(ExtractError::unavailable(format!("TwitCasting: {user} is not live (their past broadcasts: https://twitcasting.tv/{user}/show)"))),
    }
}

/// The history page links: each broadcast, and the next page's link (`/show/<n>-<id>` or `?type=history&page=<n>-<id>`).
fn history_page(page: &str, user: &str, next: usize) -> (Vec<String>, Option<String>) {
    let movies = crate::extract::util::regex_cached(r#"(?s)<a\s+class="tw-movie-thumbnail2"\s+href="(/[^/"]+/movie/\d+)""#)
        .unwrap()
        .captures_iter(page)
        .map(|c| format!("https://twitcasting.tv{}", &c[1]))
        .collect();
    let u = regex::escape(user);
    let next = search(page, &[&format!(r#"<a href="(/{u}/show/{next}-\d+)[?"]"#), &format!(r#"href="(/{u}/archive\?type=history&(?:amp;)?page={next}-\d+[^"]*)""#)])
        .map(|h| format!("https://twitcasting.tv{}", html_unescape(&h)));
    (movies, next)
}

async fn history(http: &Http, user: &str) -> Result<Extracted> {
    let mut entries: Vec<Entry> = Vec::new();
    let mut next = Some(format!("https://twitcasting.tv/{user}/show?filter=watchable"));
    let mut n = 1;
    while let Some(link) = next.take() {
        let (_, page) = http.get_text(&link, &[]).await?;
        let (movies, more) = history_page(&page, user, n);
        for m in movies {
            if !entries.iter().any(|e| e.url == m) {
                entries.push(Entry { id: m.rsplit('/').next().map(str::to_string), url: m, ..Default::default() });
            }
        }
        next = more;
        n += 1;
        if n > 500 {
            break;
        }
    }
    Ok(Extracted::Playlist(Playlist {
        id: user.to_string(),
        title: format!("{user} - Live History"),
        extractor: "TwitCastingUser".into(),
        webpage_url: format!("https://twitcasting.tv/{user}/show"),
        uploader: None,
        entries,
    }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Movie(user, id) => movie(http, url, &user, &id).await,
        Kind::User(user) => history(http, &user).await,
        Kind::Live(user) => live(http, &user).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn k(url: &str) -> Option<String> {
        kind(url).map(|k| match k {
            Kind::Movie(u, i) => format!("movie {u} {i}"),
            Kind::User(u) => format!("user {u}"),
            Kind::Live(u) => format!("live {u}"),
        })
    }

    #[test]
    fn kinds() {
        assert_eq!(k("https://twitcasting.tv/ivetesangalo/movie/2357609").as_deref(), Some("movie ivetesangalo 2357609"));
        assert_eq!(k("https://twitcasting.tv/loft_heaven/twplayer/685979292").as_deref(), Some("movie loft_heaven 685979292"));
        assert_eq!(k("https://twitcasting.tv/natsuiromatsuri/archive/").as_deref(), Some("user natsuiromatsuri"));
        assert_eq!(k("https://twitcasting.tv/noriyukicas/show").as_deref(), Some("user noriyukicas"));
        assert_eq!(k("https://twitcasting.tv/ivetesangalo").as_deref(), Some("live ivetesangalo"));
        assert_eq!(k("https://twitcasting.tv/c:unusedlive").as_deref(), Some("live c:unusedlive"));
        assert_eq!(k("https://twitcasting.tv/a/movie/5#dx-item=1").as_deref(), Some("movie a 5"));
        assert!(k("https://twitcasting.tv/a/b/c").is_none());
        assert!(k("https://example.com/twitcasting.tv/a").is_none());
    }

    #[test]
    fn page_parsing() {
        let rev: String = super::super::common::base64_encode(br#"{"2":[{"source":{"url":"https://x/a.m3u8"},"duration":5000}]}"#, false).chars().rev().collect();
        let page = format!("<div data-movie-playlist='{rev}'></div>");
        let p = movie_playlist(&page).unwrap();
        assert_eq!(jstr(&p[0], &["source", "url"]).as_deref(), Some("https://x/a.m3u8"));
        assert_eq!(rfc2822("Fri, 04 Jun 2021 19:21:54 +0900"), Some(1622802114));
        let hist = r#"<a class="tw-movie-thumbnail2" href="/u/movie/9"><a href="/u/archive?type=history&amp;page=1-8&amp;watchable=1">"#;
        let (m, next) = history_page(hist, "u", 1);
        assert_eq!(m, vec!["https://twitcasting.tv/u/movie/9".to_string()]);
        assert_eq!(next.as_deref(), Some("https://twitcasting.tv/u/archive?type=history&page=1-8&watchable=1"));
    }
}
