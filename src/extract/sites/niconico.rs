//! Niconico videos (`nicovideo.jp/watch/<id>`, `nico.ms/<id>`, `embed.nicovideo.jp/watch/<id>`) through the watch
//! API (as a guest, or signed in with `--cookies`) and the HLS access-rights API, whose `domand_bid` cookie the
//! stream needs. Members-only, paid and premium-only videos answer LOGIN_REQUIRED; Japan-only ones GEO_BLOCKED.
//!
//! Lists through the nvapi JSON API: mylists (`/mylist/<n>`), series (`/series/<n>`), a user's uploads
//! (`/user/<n>[/video]`) and, signed in, the watch history and likes (`/my/history`, `/my/history/like`). Search and
//! tag result pages (`/search/<q>`, `/tag/<t>`) read the page's server response (32 per page; a `page=` in the link
//! keeps to that page). Channel video lists and channel searches (`ch.nicovideo.jp/<ch>/video[/member|pay|...]`,
//! `ch.nicovideo.jp/search/<q>`) are read page by page; a channel's `/video/so<n>` link is that video.
//!
//! Live broadcasts and timeshifts (`live.nicovideo.jp/watch/lv<n>`): the page names the watch WebSocket; dx opens it
//! itself (a small RFC 6455 client over the same rustls stack the rest of dx uses, not through `--proxy`), asks for
//! the HLS stream as the web player does, and keeps the seat alive from a background task while the process runs.
//! Ended programmes without a watchable timeshift, and ones not started yet, answer VIDEO_UNAVAILABLE.

use crate::extract::util::{date_from_unix, enc, host, html_unescape, jnum, jstr, ju64, path_parts, query_param, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Thumbnail};
use regex::Regex;
use serde_json::{json, Value};

const FRONTEND: [(&str, &str); 2] = [("X-Frontend-ID", "6"), ("X-Frontend-Version", "0")];
const LIST_HEADERS: [(&str, &str); 3] = [("X-Frontend-ID", "6"), ("X-Frontend-Version", "0"), ("X-Niconico-Language", "en-us")];

/// The kinds of Niconico page dx reads.
#[derive(Debug, PartialEq)]
enum Page {
    Video(String),
    Mylist(String),
    Series(String),
    /// `history` or `history/like`.
    History(String),
    Search(String),
    Tag(String),
    User(String),
    Live(String),
    /// (channel or search keyword, is a search, `so<n>` video slug)
    Channel(String, bool, Option<String>),
}

fn cap1(re: &str, s: &str) -> Option<String> {
    Regex::new(re).ok()?.captures(s)?.get(1).map(|m| m.as_str().to_string())
}

fn page(url: &str) -> Option<Page> {
    if let Some(id) = video_id(url) {
        return Some(Page::Video(id));
    }
    let nv = r"^https?://(?:(?:www\.|sp\.)?nicovideo\.jp|nico\.ms)/";
    if let Some(id) = cap1(&format!(r"{nv}(?:user/\d+/)?(?:my/)?mylist/(?:#/)?(\d+)"), url) {
        return Some(Page::Mylist(id));
    }
    if let Some(id) = cap1(r"^https?://(?:(?:www\.|sp\.)?nicovideo\.jp(?:/user/\d+)?|nico\.ms)/series/(\d+)", url) {
        return Some(Page::Series(id));
    }
    if let Some(id) = cap1(r"^https?://(?:www\.|sp\.)?nicovideo\.jp/my/(history(?:/like)?)", url) {
        return Some(Page::History(id));
    }
    if let Some(q) = cap1(r"^https?://(?:www\.)?nicovideo\.jp/search/([^?#&]+)", url) {
        return Some(Page::Search(q));
    }
    if let Some(t) = cap1(r"^https?://(?:www\.)?nicovideo\.jp/tag/([^?#&]+)", url) {
        return Some(Page::Tag(t));
    }
    if let Some(id) = cap1(r"^https?://(?:www\.)?nicovideo\.jp/user/(\d+)(?:/video)?/?(?:$|[#?])", url) {
        return Some(Page::User(id));
    }
    if let Some(id) = cap1(r"^https?://(?:sp\.)?live2?\.nicovideo\.jp/(?:watch|gate)/(lv\d+)", url) {
        return Some(Page::Live(id));
    }
    if let Some(c) = Regex::new(r"^https?://ch\.nicovideo\.jp/([\w-]+)/video/?(continuation|member|pay|so\d{8})?(?:[/?#]|$)").ok()?.captures(url) {
        return Some(Page::Channel(c[1].to_string(), false, c.get(2).map(|m| m.as_str().to_string()).filter(|s| s.starts_with("so"))));
    }
    cap1(r"^https?://ch\.nicovideo\.jp/search/([^/?#]+)", url).map(|q| Page::Channel(q, true, None))
}

pub fn matches(url: &str) -> bool {
    page(url).is_some()
}

/// Percent-decoded path text (a search keyword or tag).
fn unquote(s: &str) -> String {
    url::form_urlencoded::parse(format!("x={}", s.replace('+', "%2B")).as_bytes()).next().map(|(_, v)| v.into_owned()).unwrap_or_else(|| s.to_string())
}

fn watch_entry(v: &Value) -> Option<Entry> {
    let id = jstr(v, &["id"])?;
    Some(Entry {
        url: format!("https://www.nicovideo.jp/watch/{id}"),
        title: jstr(v, &["title"]),
        duration: jnum(v, &["duration"]),
        uploader: jstr(v, &["owner", "name"]),
        id: Some(id),
    })
}

/// The videos of an nvapi list answer (`items[].video`, or the items themselves).
fn list_entries(data: &Value) -> Vec<Entry> {
    data["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|it| {
            let v = ["video", "essential"].iter().map(|k| &it[*k]).find(|v| v.is_object()).unwrap_or(it);
            watch_entry(v)
        })
        .collect()
}

fn playlist(id: &str, title: Option<String>, extractor: &str, url: &str, uploader: Option<String>, entries: Vec<Entry>) -> Extracted {
    Extracted::Playlist(Playlist { id: id.to_string(), title: title.unwrap_or_else(|| id.to_string()), extractor: extractor.into(), webpage_url: url.to_string(), uploader, entries })
}

/// Pages through an nvapi list (`page`, `pageSize=100`) until it runs out; `pick` finds the list in an answer.
async fn nvapi_pages(http: &Http, base: &str, pick: fn(&Value) -> &Value) -> Result<(Value, Vec<Entry>)> {
    let mut entries = Vec::new();
    let mut first = Value::Null;
    for p in 1..=200 {
        let sep = if base.contains('?') { '&' } else { '?' };
        let (status, r) = http.get_json_status(&format!("{base}{sep}pageSize=100&page={p}"), &LIST_HEADERS).await?;
        if status == 401 {
            return Err(ExtractError::login("Niconico: this list needs a signed-in session (pass --cookies)"));
        }
        if status >= 400 {
            let code = jstr(&r, &["meta", "errorCode"]).unwrap_or_else(|| status.to_string());
            return Err(if status == 404 { ExtractError::unavailable(format!("Niconico: list not found ({code})")) } else { ExtractError::new("HTTP_STATUS", format!("Niconico answered {status} ({code})")) });
        }
        let d = pick(&r["data"]).clone();
        let got = list_entries(&d);
        let more = d["hasNext"].as_bool();
        let total = d["totalCount"].as_u64().or_else(|| d["totalItemCount"].as_u64());
        if p == 1 {
            first = r["data"].clone();
        }
        let n = got.len();
        entries.extend(got);
        let done = n == 0 || more == Some(false) || total.is_some_and(|t| entries.len() as u64 >= t) || (more.is_none() && total.is_none() && n < 100);
        if done {
            break;
        }
    }
    Ok((first, entries))
}

/// The video ids of a search or tag result page: its server response JSON, else the old `data-video-id` markup.
fn search_ids(page: &str) -> (Vec<Entry>, bool) {
    if let Some(raw) = cap1(r#"<meta name="server-response"\s+content="([^"]*)""#, page) {
        if let Ok(v) = serde_json::from_str::<Value>(&html_unescape(&raw)) {
            let resp = &v["data"]["response"];
            if let Some(d) = resp.as_object().and_then(|o| o.iter().find(|(k, _)| k.starts_with("$getSearchVideo")).map(|(_, x)| &x["data"])) {
                let items = d["items"].as_array().into_iter().flatten().filter_map(watch_entry).collect();
                return (items, d["hasNext"].as_bool().unwrap_or(false));
            }
        }
    }
    let ids: Vec<Entry> = Regex::new(r#"data-video-id=["']?([^"' >]+)"#)
        .unwrap()
        .captures_iter(page)
        .map(|c| Entry { url: format!("https://www.nicovideo.jp/watch/{}", &c[1]), id: Some(c[1].to_string()), ..Default::default() })
        .collect();
    let more = !ids.is_empty();
    (ids, more)
}

async fn search(http: &Http, url: &str, kind: &str, q: &str) -> Result<Extracted> {
    let base = url.split('#').next().unwrap_or(url);
    let only = query_param(base, "page").and_then(|p| p.parse::<u32>().ok());
    let mut entries: Vec<Entry> = Vec::new();
    let pages: Vec<u32> = match only {
        Some(p) => vec![p],
        None => (1..=50).collect(),
    };
    for p in pages {
        let link = match url::Url::parse(base) {
            Ok(mut u) => {
                let kept: Vec<(String, String)> = u.query_pairs().filter(|(k, _)| k != "page").map(|(k, v)| (k.into_owned(), v.into_owned())).collect();
                u.query_pairs_mut().clear().extend_pairs(kept).append_pair("page", &p.to_string());
                u.to_string()
            }
            Err(_) => format!("{base}?page={p}"),
        };
        let (_, text) = http.get_text(&link, &[]).await?;
        let (got, more) = search_ids(&text);
        let n = got.len();
        for e in got {
            if !entries.iter().any(|x| x.id == e.id) {
                entries.push(e);
            }
        }
        if n == 0 || !more {
            break;
        }
    }
    let q = unquote(q);
    Ok(playlist(&q, Some(q.clone()), kind, url, None, entries))
}

/// A channel page's video links (`<a class="watchLink" href=...>`).
fn channel_links(page: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for c in Regex::new(r#"<a\b[^>]*\bclass="[^"]*\bwatchLink\b[^"]*"[^>]*>"#).unwrap().find_iter(page) {
        if let Some(h) = cap1(r#"\bhref="([^"]+)""#, c.as_str()) {
            let h = html_unescape(&h);
            if h.starts_with("http") && !out.contains(&h) {
                out.push(h);
            }
        }
    }
    out
}

async fn channel(http: &Http, url: &str, id: &str, is_search: bool, slug: Option<String>) -> Result<Extracted> {
    if let Some(so) = slug {
        return Ok(Extracted::Url { url: format!("https://www.nicovideo.jp/watch/{so}") });
    }
    let base = url.split('#').next().unwrap_or(url);
    let (_, first) = http.get_text(base, &[]).await?;
    let name = cap1(r#"(?s)class="channel_name"[^>]*>\s*<a\b[^>]*href="/?([^"/]+)"#, &first);
    let site = crate::extract::util::meta(&first, &["og:site_name"]);
    let keyword = is_search.then(|| unquote(id));
    let title = [site, keyword.clone()].into_iter().flatten().reduce(|a, b| format!("{a} - {b}"));
    let only = query_param(base, "page").and_then(|p| p.parse::<u32>().ok());
    let mut links = channel_links(&first);
    if only.is_none() {
        for p in 2..=200 {
            let link = match url::Url::parse(base) {
                Ok(mut u) => {
                    u.query_pairs_mut().append_pair("page", &p.to_string());
                    u.to_string()
                }
                Err(_) => break,
            };
            let Ok((_, text)) = http.get_text(&link, &[]).await else { break };
            let got = channel_links(&text);
            let before = links.len();
            for g in got {
                if !links.contains(&g) {
                    links.push(g);
                }
            }
            if links.len() == before {
                break;
            }
        }
    }
    let pid = name.unwrap_or_else(|| keyword.clone().unwrap_or_else(|| id.to_string()));
    let entries = links.into_iter().map(|u| Entry { id: u.rsplit('/').next().map(|s| s.split('?').next().unwrap_or(s).to_string()), url: u, ..Default::default() }).collect();
    Ok(playlist(&pid, title, "niconico:channel", url, None, entries))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match page(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Page::Video(_) => extract_video(http, url).await,
        Page::Mylist(id) => {
            let (d, entries) = nvapi_pages(http, &format!("https://nvapi.nicovideo.jp/v2/mylists/{id}"), |d| &d["mylist"]).await?;
            let m = &d["mylist"];
            Ok(playlist(&id, jstr(m, &["name"]), "niconico:playlist", url, jstr(m, &["owner", "name"]), entries))
        }
        Page::Series(id) => {
            let (d, entries) = nvapi_pages(http, &format!("https://nvapi.nicovideo.jp/v2/series/{id}"), |d| d).await?;
            let s = &d["detail"];
            let owner = jstr(s, &["owner", "user", "nickname"]).or_else(|| jstr(s, &["owner", "channel", "name"]));
            Ok(playlist(&id, jstr(s, &["title"]), "niconico:series", url, owner, entries))
        }
        Page::History(id) => {
            let path = if id == "history/like" { "likes" } else { "watch/history" };
            let (_, entries) = nvapi_pages(http, &format!("https://nvapi.nicovideo.jp/v1/users/me/{path}"), |d| d).await.map_err(|e| {
                // A guest gets 401 or 404 for "me".
                if http.has_cookies_for("https://www.nicovideo.jp/") { e } else { ExtractError::login("Niconico: your history and likes need a signed-in session (pass --cookies)") }
            })?;
            Ok(playlist(&id, None, "niconico:history", url, None, entries))
        }
        Page::User(id) => {
            let api = format!("https://nvapi.nicovideo.jp/v2/users/{id}/videos?sortKey=registeredAt&sortOrder=desc");
            let (_, entries) = nvapi_pages(http, &api, |d| d).await?;
            Ok(playlist(&id, None, "NiconicoUser", url, None, entries))
        }
        Page::Search(q) => search(http, url, "nicovideo:search_url", &q).await,
        Page::Tag(t) => search(http, url, "niconico:tag", &t).await,
        Page::Channel(id, is_search, slug) => channel(http, url, &id, is_search, slug).await,
        Page::Live(id) => live(http, url, &id).await,
    }
}

fn video_id(url: &str) -> Option<String> {
    let h = host(url);
    let p = path_parts(url);
    let raw = match h.as_str() {
        "nico.ms" => p.first()?.clone(),
        "nicovideo.jp" | "sp.nicovideo.jp" | "embed.nicovideo.jp" => match p.as_slice() {
            [w, id, ..] if w == "watch" || w == "shorts" => id.clone(),
            _ => return None,
        },
        _ => return None,
    };
    let digits = raw.trim_start_matches(|c: char| c.is_ascii_lowercase());
    let ok = raw.len() - digits.len() <= 2 && !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit());
    ok.then_some(raw)
}

fn refusal(reason: &str, msg: String) -> ExtractError {
    match reason {
        "DOMESTIC_VIDEO" | "HIGH_RISK_COUNTRY_VIDEO" => ExtractError::new("GEO_BLOCKED", "Niconico: this video plays only in Japan (try --proxy)"),
        "CHANNEL_MEMBER_ONLY" | "HARMFUL_VIDEO" | "HIDDEN_VIDEO" | "PPV_VIDEO" | "PREMIUM_ONLY" => ExtractError::login(format!("Niconico: {msg} (pass --cookies from a signed-in session)")),
        _ => ExtractError::unavailable(format!("Niconico: {msg}")),
    }
}

async fn extract_video(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let path = if http.has_cookies_for("https://www.nicovideo.jp/") { "v3" } else { "v3_guest" };
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    let (_, resp) = http.get_json_status(&format!("https://www.nicovideo.jp/api/watch/{path}/{id}?actionTrackId=AAAAAAAAAA_{now}"), &FRONTEND).await?;
    let d = &resp["data"];
    if jnum(&resp, &["meta", "status"]) != Some(200.0) {
        let reason = jstr(d, &["reasonCode"]).unwrap_or_default();
        let code = jstr(&resp, &["meta", "errorCode"]).unwrap_or_else(|| "error".into());
        return Err(refusal(&reason, format!("{code} {reason}").trim().to_string()));
    }
    let dm = &d["media"]["domand"];
    let avail = |k: &str| -> Vec<String> {
        dm[k].as_array().into_iter().flatten().filter(|v| v["isAvailable"].as_bool() == Some(true)).filter_map(|v| jstr(v, &["id"])).collect()
    };
    let (videos, audios) = (avail("videos"), avail("audios"));
    let key = jstr(dm, &["accessRightKey"]);
    let track = jstr(d, &["client", "watchTrackId"]);
    let (Some(key), Some(track)) = (key, track) else {
        return Err(ExtractError::login("Niconico: no stream for guests (pass --cookies from a signed-in session)"));
    };
    if videos.is_empty() || audios.is_empty() {
        return Err(ExtractError::login("Niconico: no stream for guests (pass --cookies from a signed-in session)"));
    }
    let outputs: Vec<Value> = videos.iter().flat_map(|v| audios.iter().map(move |a| json!([v, a]))).collect();
    let mut h: Vec<(&str, &str)> = FRONTEND.to_vec();
    h.extend([("Accept", "application/json;charset=utf-8"), ("X-Access-Right-Key", key.as_str()), ("X-Request-With", "https://www.nicovideo.jp")]);
    let (rights, cookies) = http
        .post_json_cookies(&format!("https://nvapi.nicovideo.jp/v1/watch/{id}/access-rights/hls?actionTrackId={track}"), &json!({ "outputs": outputs }), &h)
        .await?;
    let m3u8 = jstr(&rights, &["data", "contentUrl"]).ok_or_else(|| ExtractError::unavailable("Niconico gave no stream link"))?;
    let mut f = Format::hls("hls", &m3u8);
    let bid: Vec<&String> = cookies.iter().filter(|c| c.starts_with("domand_bid=")).collect();
    if let Some(c) = bid.first() {
        f = f.header("Cookie", c);
    }
    let v = &d["video"];
    let ts = jstr(v, &["registeredAt"]).and_then(|t| unix_from_iso(&t));
    let owner = if d["channel"].is_object() { &d["channel"] } else { &d["owner"] };
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(v, &["title"]).unwrap_or_else(|| id.clone()),
        extractor: "niconico".into(),
        webpage_url: format!("https://www.nicovideo.jp/watch/{id}"),
        description: jstr(v, &["description"]),
        uploader: jstr(owner, &["nickname"]).or_else(|| jstr(owner, &["name"])),
        uploader_id: jstr(owner, &["id"]),
        duration: jnum(v, &["duration"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        view_count: ju64(v, &["count", "view"]),
        like_count: ju64(v, &["count", "like"]),
        tags: d["tag"]["items"].as_array().map(|a| a.iter().filter_map(|t| jstr(t, &["name"])).collect()).unwrap_or_default(),
        thumbnail: jstr(v, &["thumbnail", "ogp"]).or_else(|| jstr(v, &["thumbnail", "largeUrl"])).or_else(|| jstr(v, &["thumbnail", "url"])),
        formats: vec![f],
        http_headers: [("Referer".to_string(), "https://www.nicovideo.jp/".to_string()), ("Origin".to_string(), "https://www.nicovideo.jp".to_string())].into(),
        ..Default::default()
    }))
}

/// A minimal WebSocket client (RFC 6455) over TLS: text frames out (masked), text frames in, pings answered.
mod ws {
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;
    use tokio_rustls::client::TlsStream;

    pub struct Ws {
        s: TlsStream<TcpStream>,
        buf: Vec<u8>,
    }

    /// A few random bytes (the frame masks and the handshake key need not be secret).
    fn rand_bytes<const N: usize>() -> [u8; N] {
        use std::sync::atomic::{AtomicU64, Ordering};
        static CTR: AtomicU64 = AtomicU64::new(0x9e37_79b9_7f4a_7c15);
        let mut out = [0u8; N];
        for chunk in out.chunks_mut(8) {
            let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0);
            let mut z = t ^ CTR.fetch_add(0x9e37_79b9_7f4a_7c15, Ordering::Relaxed);
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^= z >> 31;
            chunk.copy_from_slice(&z.to_le_bytes()[..chunk.len()]);
        }
        out
    }

    fn b64(data: &[u8]) -> String {
        const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for c in data.chunks(3) {
            let n = (u32::from(c[0]) << 16) | (u32::from(*c.get(1).unwrap_or(&0)) << 8) | u32::from(*c.get(2).unwrap_or(&0));
            for k in 0..4 {
                out.push(if k <= c.len() { A[((n >> (18 - 6 * k)) & 63) as usize] as char } else { '=' });
            }
        }
        out
    }

    /// One client frame: FIN, `opcode`, masked `payload`.
    pub fn frame(opcode: u8, payload: &[u8], mask: [u8; 4]) -> Vec<u8> {
        let mut f = vec![0x80 | opcode];
        let n = payload.len();
        if n < 126 {
            f.push(0x80 | n as u8);
        } else if n < 65536 {
            f.push(0x80 | 126);
            f.extend_from_slice(&(n as u16).to_be_bytes());
        } else {
            f.push(0x80 | 127);
            f.extend_from_slice(&(n as u64).to_be_bytes());
        }
        f.extend_from_slice(&mask);
        f.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
        f
    }

    /// A whole frame at the start of `buf`: (FIN, opcode, payload, bytes used), or None if more bytes are needed.
    pub fn parse(buf: &[u8]) -> Option<(bool, u8, Vec<u8>, usize)> {
        if buf.len() < 2 {
            return None;
        }
        let (fin, op, masked) = (buf[0] & 0x80 != 0, buf[0] & 0x0f, buf[1] & 0x80 != 0);
        let (mut len, mut at) = (u64::from(buf[1] & 0x7f), 2usize);
        if len == 126 {
            len = u64::from(u16::from_be_bytes(buf.get(2..4)?.try_into().ok()?));
            at = 4;
        } else if len == 127 {
            len = u64::from_be_bytes(buf.get(2..10)?.try_into().ok()?);
            at = 10;
        }
        let mask: Option<[u8; 4]> = if masked {
            let m = buf.get(at..at + 4)?.try_into().ok()?;
            at += 4;
            Some(m)
        } else {
            None
        };
        let end = at.checked_add(usize::try_from(len).ok()?)?;
        let mut payload = buf.get(at..end)?.to_vec();
        if let Some(m) = mask {
            payload.iter_mut().enumerate().for_each(|(i, b)| *b ^= m[i % 4]);
        }
        Some((fin, op, payload, end))
    }

    impl Ws {
        pub async fn connect(url: &str, origin: &str, user_agent: &str) -> Result<Ws, String> {
            let u = url::Url::parse(url).map_err(|e| e.to_string())?;
            if u.scheme() != "wss" {
                return Err(format!("not a wss link: {url}"));
            }
            let host = u.host_str().ok_or("no host")?.to_string();
            let port = u.port().unwrap_or(443);
            let path = match u.query() {
                Some(q) => format!("{}?{q}", u.path()),
                None => u.path().to_string(),
            };
            let tcp = tokio::time::timeout(Duration::from_secs(20), TcpStream::connect((host.as_str(), port)))
                .await
                .map_err(|_| "connection timed out".to_string())?
                .map_err(|e| e.to_string())?;
            let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
            let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
            let config = rustls::ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .map_err(|e| e.to_string())?
                .with_root_certificates(roots)
                .with_no_client_auth();
            let name = rustls::pki_types::ServerName::try_from(host.clone()).map_err(|e| e.to_string())?;
            let s = tokio::time::timeout(Duration::from_secs(20), tokio_rustls::TlsConnector::from(Arc::new(config)).connect(name, tcp))
                .await
                .map_err(|_| "TLS handshake timed out".to_string())?
                .map_err(|e| e.to_string())?;
            let mut ws = Ws { s, buf: Vec::new() };
            let key = b64(&rand_bytes::<16>());
            let req = format!(
                "GET {path} HTTP/1.1\r\nHost: {host}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\nOrigin: {origin}\r\nUser-Agent: {user_agent}\r\n\r\n"
            );
            ws.s.write_all(req.as_bytes()).await.map_err(|e| e.to_string())?;
            loop {
                if let Some(end) = ws.buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&ws.buf[..end]).to_string();
                    ws.buf.drain(..end + 4);
                    let status = head.lines().next().unwrap_or("");
                    if !status.contains(" 101") {
                        return Err(format!("the server refused the WebSocket ({status})"));
                    }
                    return Ok(ws);
                }
                ws.fill().await?;
            }
        }

        async fn fill(&mut self) -> Result<(), String> {
            let mut chunk = [0u8; 8192];
            let n = tokio::time::timeout(Duration::from_secs(60), self.s.read(&mut chunk)).await.map_err(|_| "timed out".to_string())?.map_err(|e| e.to_string())?;
            if n == 0 {
                return Err("connection closed".into());
            }
            self.buf.extend_from_slice(&chunk[..n]);
            Ok(())
        }

        pub async fn send(&mut self, text: &str) -> Result<(), String> {
            self.s.write_all(&frame(0x1, text.as_bytes(), rand_bytes::<4>())).await.map_err(|e| e.to_string())
        }

        /// The next text message (pings answered on the way); None once the server closes.
        pub async fn recv(&mut self) -> Result<Option<String>, String> {
            let mut msg: Vec<u8> = Vec::new();
            loop {
                let Some((fin, op, payload, used)) = parse(&self.buf) else {
                    self.fill().await?;
                    continue;
                };
                self.buf.drain(..used);
                match op {
                    0x8 => return Ok(None),
                    0x9 => self.s.write_all(&frame(0xA, &payload, rand_bytes::<4>())).await.map_err(|e| e.to_string())?,
                    0x0..=0x2 => {
                        msg.extend_from_slice(&payload);
                        if fin {
                            return Ok(Some(String::from_utf8_lossy(&msg).into_owned()));
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

/// Keeps a live watch seat: `keepSeat` every `interval` seconds and `pong` for each `ping`, until the socket closes.
async fn keep_seat(mut sock: ws::Ws, interval: u64) {
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(interval.clamp(10, 120)));
    tick.tick().await;
    loop {
        tokio::select! {
            _ = tick.tick() => {
                if sock.send(r#"{"type":"keepSeat"}"#).await.is_err() {
                    return;
                }
            }
            m = sock.recv() => match m {
                Ok(Some(m)) => {
                    let v: Value = serde_json::from_str(&m).unwrap_or(Value::Null);
                    match jstr(&v, &["type"]).as_deref() {
                        Some("ping") => {
                            if sock.send(r#"{"type":"pong"}"#).await.is_err() {
                                return;
                            }
                        }
                        Some("disconnect") => return,
                        _ => {}
                    }
                }
                _ => return,
            }
        }
    }
}

/// The `data-props` JSON of the live page's `<script id="embedded-data">`.
fn embedded_data(page: &str) -> Option<Value> {
    let tag = Regex::new(r#"<script[^>]+id="embedded-data"[^>]*>"#).ok()?.find(page)?;
    let raw = cap1(r#"data-props="([^"]*)""#, tag.as_str())?;
    serde_json::from_str(&html_unescape(&raw)).ok()
}

fn live_thumbnails(program: &Value) -> Vec<Thumbnail> {
    let mut out = Vec::new();
    for (_, v) in program["thumbnail"].as_object().into_iter().flatten() {
        match v {
            Value::String(u) if u.starts_with("http") => out.push(Thumbnail { url: u.clone(), width: None, height: None }),
            Value::Object(o) => {
                for (k, u) in o {
                    let Some(u) = u.as_str().filter(|u| u.starts_with("http")) else { continue };
                    let wh = Regex::new(r"(\d+)x(\d+)").unwrap().captures(k).map(|c| (c[1].parse().ok(), c[2].parse().ok()));
                    let (width, height) = wh.unwrap_or((None, None));
                    out.push(Thumbnail { url: u.to_string(), width, height });
                }
            }
            _ => {}
        }
    }
    out.sort_by_key(|t| t.width.unwrap_or(0));
    out
}

async fn live(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let page_url = format!("https://live.nicovideo.jp/watch/{id}");
    let (final_url, mut page) = match http.get_text(&page_url, &[]).await {
        Ok(r) => r,
        Err(e) if e.code == "NOT_FOUND" => return Err(ExtractError::unavailable(format!("Niconico Live: {id} not found"))),
        Err(e) => return Err(e),
    };
    if final_url.contains("age_auth") {
        if !http.has_cookies_for("https://www.nicovideo.jp/") {
            return Err(ExtractError::login("Niconico Live: age-restricted (pass --cookies from a signed-in session)"));
        }
        let (_, retry) = http.get_text(&page_url, &[("Cookie", &format!("{}; age_auth=1", http.cookie_header("https://live.nicovideo.jp/").unwrap_or_default()))]).await?;
        page = retry;
    }
    let d = embedded_data(&page).ok_or_else(|| {
        match cap1(r#"(?s)class="message"[^>]*>(.*?)</"#, &page) {
            Some(m) => ExtractError::unavailable(format!("Niconico Live: {}", html_unescape(m.trim()))),
            None => ExtractError::parse("Niconico Live: no embedded data in the page"),
        }
    })?;
    let program = &d["program"];
    let title = jstr(program, &["title"]).or_else(|| crate::extract::util::meta(&page, &["og:title", "twitter:title"])).unwrap_or_else(|| id.to_string());
    let ws_url = jstr(&d, &["site", "relive", "webSocketUrl"]).filter(|u| u.starts_with("ws"));
    let Some(ws_url) = ws_url else {
        let status = jstr(program, &["status"]).unwrap_or_default();
        return Err(match status.as_str() {
            "RELEASED" | "TEST" => ExtractError::unavailable(format!("Niconico Live: {title} has not started yet")),
            "ENDED" => ExtractError::login(format!("Niconico Live: {title} has ended; its timeshift (if any) needs a signed-in session with it reserved (--cookies)")),
            _ => ExtractError::login(format!("Niconico Live: no stream offered for {title} (members-only? pass --cookies)")),
        });
    };
    let frontend = match &d["site"]["frontendId"] {
        Value::Number(n) => n.to_string(),
        Value::String(s) if !s.is_empty() => s.clone(),
        _ => "9".into(),
    };
    let ws_url = format!("{ws_url}{}frontend_id={}", if ws_url.contains('?') { '&' } else { '?' }, enc(&frontend));
    let mut sock = ws::Ws::connect(&ws_url, "https://live.nicovideo.jp", &http.user_agent).await.map_err(|e| ExtractError::new("NETWORK", format!("Niconico Live WebSocket: {e}")))?;
    let start = json!({"type": "startWatching", "data": {
        "reconnect": false,
        "room": {"commentable": true, "protocol": "webSocket"},
        "stream": {"accessRightMethod": "single_cookie", "chasePlay": false, "latency": "high", "protocol": "hls", "quality": "abr"},
    }});
    sock.send(&start.to_string()).await.map_err(|e| ExtractError::new("NETWORK", format!("Niconico Live WebSocket: {e}")))?;
    let mut keep = 30u64;
    let stream = loop {
        let msg = tokio::time::timeout(std::time::Duration::from_secs(30), sock.recv())
            .await
            .map_err(|_| ExtractError::new("NETWORK", "Niconico Live: no stream offered within 30 s"))?
            .map_err(|e| ExtractError::new("NETWORK", format!("Niconico Live WebSocket: {e}")))?
            .ok_or_else(|| ExtractError::unavailable("Niconico Live: the server closed the connection"))?;
        let v: Value = serde_json::from_str(&msg).unwrap_or(Value::Null);
        match jstr(&v, &["type"]).as_deref() {
            Some("stream") => break v["data"].clone(),
            Some("seat") => keep = jnum(&v, &["data", "keepIntervalSec"]).map(|k| k as u64).unwrap_or(30),
            Some("ping") => {
                let _ = sock.send(r#"{"type":"pong"}"#).await;
            }
            Some("disconnect") => return Err(ExtractError::unavailable(format!("Niconico Live: disconnected ({})", jstr(&v, &["data", "reason"]).unwrap_or_default()))),
            Some("error") => {
                let code = jstr(&v, &["body", "code"]).or_else(|| jstr(&v, &["data", "code"])).unwrap_or_else(|| msg.clone());
                return Err(match code.as_str() {
                    "NO_PERMISSION" | "NOT_PLAYABLE" | "TAKEOVER" => ExtractError::login(format!("Niconico Live: {code} (pass --cookies from a signed-in session)")),
                    "TOO_MANY_CONNECTIONS" | "CONNECT_ERROR" => ExtractError::new("RATE_LIMITED", format!("Niconico Live: {code}")),
                    _ => ExtractError::unavailable(format!("Niconico Live: {code}")),
                });
            }
            _ => {}
        }
    };
    let m3u8 = jstr(&stream, &["uri"]).ok_or_else(|| ExtractError::parse("Niconico Live: no stream link"))?;
    let cookies: Vec<String> = stream["cookies"].as_array().into_iter().flatten().filter_map(|c| Some(format!("{}={}", jstr(c, &["name"])?, jstr(c, &["value"])?))).collect();
    // The seat must stay taken while the stream is read; the socket moves to a task of its own.
    tokio::spawn(keep_seat(sock, keep));
    let mut f = Format::hls("hls", &m3u8).header("Origin", "https://live.nicovideo.jp").header("Referer", "https://live.nicovideo.jp/");
    if !cookies.is_empty() {
        f = f.header("Cookie", &cookies.join("; "));
    }
    let sg = &d["socialGroup"];
    let thumbs = live_thumbnails(program);
    let ended = jstr(program, &["status"]).as_deref() == Some("ENDED");
    let ts = jnum(program, &["beginTime"]).map(|t| t as i64);
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title,
        extractor: "niconico:live".into(),
        webpage_url: if url.contains("live.nicovideo.jp") { page_url.clone() } else { url.to_string() },
        description: jstr(program, &["description"]).map(|d| html_unescape(&Regex::new(r"<[^>]+>").unwrap().replace_all(&d, ""))),
        channel: jstr(sg, &["name"]),
        channel_id: jstr(sg, &["id"]),
        uploader: jstr(program, &["supplier", "name"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        is_live: Some(!ended),
        thumbnail: thumbs.last().map(|t| t.url.clone()),
        thumbnails: thumbs,
        formats: vec![f],
        http_headers: [("Origin".to_string(), "https://live.nicovideo.jp".to_string()), ("Referer".to_string(), "https://live.nicovideo.jp/".to_string())].into(),
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(url: &str) -> Option<Page> {
        page(url)
    }

    #[test]
    fn pages() {
        let s = |x: &str| x.to_string();
        assert_eq!(p("http://www.nicovideo.jp/mylist/27411728"), Some(Page::Mylist(s("27411728"))));
        assert_eq!(p("https://www.nicovideo.jp/user/805442/mylist/27411728"), Some(Page::Mylist(s("27411728"))));
        assert_eq!(p("https://www.nicovideo.jp/my/mylist/#/68048635"), Some(Page::Mylist(s("68048635"))));
        assert_eq!(p("https://www.nicovideo.jp/user/44113208/series/110226"), Some(Page::Series(s("110226"))));
        assert_eq!(p("https://www.nicovideo.jp/series/12312/"), Some(Page::Series(s("12312"))));
        assert_eq!(p("https://nico.ms/series/203559"), Some(Page::Series(s("203559"))));
        assert_eq!(p("https://www.nicovideo.jp/my/history/video"), Some(Page::History(s("history"))));
        assert_eq!(p("https://sp.nicovideo.jp/my/history"), Some(Page::History(s("history"))));
        assert_eq!(p("https://www.nicovideo.jp/my/history/like"), Some(Page::History(s("history/like"))));
        assert_eq!(p("http://www.nicovideo.jp/search/sm9"), Some(Page::Search(s("sm9"))));
        assert_eq!(p("https://www.nicovideo.jp/search/sm9?sort=h&order=d&end=2020-12-31&start=2020-01-01"), Some(Page::Search(s("sm9"))));
        assert_eq!(p("https://www.nicovideo.jp/tag/ドキュメンタリー淫夢"), Some(Page::Tag(s("ドキュメンタリー淫夢"))));
        assert_eq!(p("https://www.nicovideo.jp/user/419948"), Some(Page::User(s("419948"))));
        assert_eq!(p("https://www.nicovideo.jp/user/419948/video?ref=x"), Some(Page::User(s("419948"))));
        assert_eq!(p("https://live.nicovideo.jp/watch/lv329299587"), Some(Page::Live(s("lv329299587"))));
        assert_eq!(p("https://sp.live2.nicovideo.jp/gate/lv1"), Some(Page::Live(s("lv1"))));
        assert_eq!(p("https://ch.nicovideo.jp/higurashianime/video"), Some(Page::Channel(s("higurashianime"), false, None)));
        assert_eq!(p("https://ch.nicovideo.jp/amiami-ssr/video?page=2"), Some(Page::Channel(s("amiami-ssr"), false, None)));
        assert_eq!(p("https://ch.nicovideo.jp/yukarisama/video/pay"), Some(Page::Channel(s("yukarisama"), false, None)));
        assert_eq!(p("https://ch.nicovideo.jp/amiami-ch/video/so44060088"), Some(Page::Channel(s("amiami-ch"), false, Some(s("so44060088")))));
        assert!(matches!(p("https://ch.nicovideo.jp/search/%E3%81%AF?channel_id=ch2585696&type=video"), Some(Page::Channel(_, true, None))));
        assert_eq!(p("https://www.nicovideo.jp/watch/sm9"), Some(Page::Video(s("sm9"))));
        assert_eq!(p("https://www.nicovideo.jp/ranking"), None);
        assert_eq!(p("https://ch.nicovideo.jp/higurashianime"), None);
        assert_eq!(unquote("%E3%81%AF+a"), "は+a");
    }

    #[test]
    fn list_and_page_parsing() {
        let d = json!({"items": [{"video": {"id": "sm1", "title": "A"}}, {"essential": {"id": "sm2"}}, {"id": "so3"}, {"x": 1}]});
        let ids: Vec<_> = list_entries(&d).into_iter().map(|e| e.id.unwrap()).collect();
        assert_eq!(ids, vec!["sm1", "sm2", "so3"]);
        let page = r#"<meta name="server-response" content="{&quot;data&quot;:{&quot;response&quot;:{&quot;$getSearchVideoV2&quot;:{&quot;data&quot;:{&quot;items&quot;:[{&quot;id&quot;:&quot;sm9&quot;}],&quot;hasNext&quot;:true}}}}}">"#;
        let (e, more) = search_ids(page);
        assert_eq!(e[0].id.as_deref(), Some("sm9"));
        assert!(more);
        let ch = r#"<a class="watchLink" href="https://www.nicovideo.jp/watch/so1">x</a><a href="https://www.nicovideo.jp/watch/so2" class="thumb watchLink">"#;
        assert_eq!(channel_links(ch), vec!["https://www.nicovideo.jp/watch/so1".to_string(), "https://www.nicovideo.jp/watch/so2".to_string()]);
        let live = r#"<script id="embedded-data" data-props="{&quot;program&quot;:{&quot;title&quot;:&quot;T&quot;,&quot;thumbnail&quot;:{&quot;huge&quot;:{&quot;s1920x1080&quot;:&quot;https://x/a.jpg&quot;}}}}"></script>"#;
        let d = embedded_data(live).unwrap();
        assert_eq!(jstr(&d, &["program", "title"]).as_deref(), Some("T"));
        assert_eq!(live_thumbnails(&d["program"])[0].width, Some(1920));
    }

    #[test]
    fn websocket_frames() {
        let f = ws::frame(0x1, b"hi", [1, 2, 3, 4]);
        assert_eq!(f, vec![0x81, 0x82, 1, 2, 3, 4, b'h' ^ 1, b'i' ^ 2]);
        // A masked frame reads back to its payload.
        assert_eq!(ws::parse(&f), Some((true, 0x1, b"hi".to_vec(), 8)));
        // Server frames are unmasked; a 126-length header carries 16 bits.
        let mut big = vec![0x81, 126, 0x01, 0x00];
        big.extend(std::iter::repeat_n(b'a', 256));
        let (fin, op, payload, used) = ws::parse(&big).unwrap();
        assert!(fin && op == 1 && payload.len() == 256 && used == 260);
        assert_eq!(ws::parse(&big[..100]), None);
    }

    #[test]
    fn ids() {
        assert_eq!(super::video_id("https://www.nicovideo.jp/watch/sm9").as_deref(), Some("sm9"));
        assert_eq!(super::video_id("https://www.nicovideo.jp/watch/1173108780").as_deref(), Some("1173108780"));
        assert_eq!(super::video_id("https://nico.ms/so38016254").as_deref(), Some("so38016254"));
        assert_eq!(super::video_id("https://embed.nicovideo.jp/watch/sm9?jsonapi=1").as_deref(), Some("sm9"));
        assert_eq!(super::video_id("https://www.nicovideo.jp/ranking"), None);
        assert_eq!(super::video_id("https://www.nicovideo.jp/watch/lv123abc"), None);
    }
}
