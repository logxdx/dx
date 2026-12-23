//! OPENREC, now mellow-fan (`openrec.tv` / `mellow-fan.com`): lives and archives (`/live/<id>`), uploads
//! (`/movie/<id>`), captures (`/capture/<id>`), playlists (`/user/<u>/playlist/<id>`), channels (`/user/<u>`) and channel
//! searches (`/user/<u>/search[/capture|/movie]?search_query=...`). Pages carry a `window.pageStore` (plain or
//! percent-encoded JSON); the HLS links come from the signed-in API (cookies `access_token`, `random`, `token`,
//! `uuid` from `--cookies`) or else the public API. Premium, membership and pay-per-view media answer LOGIN_REQUIRED;
//! a live that has not started answers NOT_LIVE. Chat replays (yt-dlp's `chats` subtitles) are not fetched.

use super::common::{cookie, get_json_lenient, re};
use crate::extract::util::{date_from_unix, enc, jnum, jstr, query_param, unix_from_iso};
use crate::extract::{Chapter, Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;
use std::sync::OnceLock;

const BASE: &str = "https://www.mellow-fan.com";
const API: &str = "https://apiv5.mellow-fan.com/api/v5";
const PUBLIC: &str = "https://public.mellow-fan.com/external/api/v5";
const REFERER: &str = "https://www.mellow-fan.com/";

#[derive(Debug, PartialEq)]
enum Page {
    Live(String),
    Movie(String),
    Capture(String),
    Playlist(String),
    Channel(String),
    Search(String, Option<String>),
}

fn page(url: &str) -> Option<Page> {
    static ITEM: OnceLock<regex::Regex> = OnceLock::new();
    static PL: OnceLock<regex::Regex> = OnceLock::new();
    static SEARCH: OnceLock<regex::Regex> = OnceLock::new();
    static CH: OnceLock<regex::Regex> = OnceLock::new();
    const HOST: &str = r"^https?://(?:www\.)?(?:mellow-fan\.com|openrec\.tv)/(?:m/)?";
    if let Some(c) = re(&ITEM, &format!(r"{HOST}(live|movie|capture)/([^/?#]+)")).captures(url) {
        let id = c[2].to_string();
        return Some(match &c[1] {
            "live" => Page::Live(id),
            "movie" => Page::Movie(id),
            _ => Page::Capture(id),
        });
    }
    if let Some(c) = re(&PL, &format!(r"{HOST}user/[^/?#]+/playlist/([^/?#]+)")).captures(url) {
        return Some(Page::Playlist(c[1].to_string()));
    }
    if let Some(c) = re(&SEARCH, &format!(r"{HOST}user/([^/?#]+)/search(?:/(capture|movie))?(?:[/?#]|$)")).captures(url) {
        return Some(Page::Search(c[1].to_string(), c.get(2).map(|m| m.as_str().to_string())));
    }
    re(&CH, &format!(r"{HOST}user/([^/?#]+)$")).captures(url).map(|c| Page::Channel(c[1].to_string()))
}

pub fn matches(url: &str) -> bool {
    page(url).is_some()
}

/// `decodeURIComponent`: `%XX` escapes to bytes, read as UTF-8.
fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Some(v) = s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The page's `window.pageStore`.
fn page_store(html: &str) -> Option<Value> {
    static ENC: OnceLock<regex::Regex> = OnceLock::new();
    let r = re(&ENC, r#"window\.pageStore\s*=\s*JSON\.parse\s*\(\s*decodeURIComponent\s*\(\s*(?:"((?:[^"\\]|\\.)*)"|'((?:[^'\\]|\\.)*)')\s*\)\s*\)"#);
    if let Some(c) = r.captures(html) {
        let raw = c.get(1).or(c.get(2))?.as_str();
        return serde_json::from_str(&percent_decode(raw)).ok();
    }
    crate::extract::util::json_after(html, "window.pageStore =").or_else(|| crate::extract::util::json_after(html, "window.pageStore="))
}

/// The headers the signed-in API takes, from the session cookies.
fn api_headers(http: &Http) -> Vec<(&'static str, String)> {
    let mut h = vec![("Referer", REFERER.to_string())];
    for (name, header) in [("access_token", "access-token"), ("random", "random"), ("token", "token"), ("uuid", "uuid")] {
        if let Some(v) = cookie(http, BASE, name).filter(|v| !v.is_empty()) {
            h.push((header, v));
        }
    }
    h
}

fn clean(s: Option<String>) -> Option<String> {
    s.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// The HLS links of a movie: the signed-in API's detail first, then the public movie API.
async fn hls_links(http: &Http, id: &str) -> Vec<String> {
    let h = api_headers(http);
    let hr: Vec<(&str, &str)> = h.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let mut links = Vec::new();
    let pick = |v: &Value, links: &mut Vec<String>| {
        for key in ["media", "subs_trial_media"] {
            for f in ["url", "url_audio"] {
                if let Some(u) = jstr(&v[key], &[f]).filter(|u| u.starts_with("http")) {
                    if !links.contains(&u) {
                        links.push(u);
                    }
                }
            }
        }
    };
    if hr.len() > 1 {
        if let Ok((200, d)) = get_json_lenient(http, &format!("{API}/movies/{id}/detail"), &hr).await {
            for item in d["data"]["items"].as_array().into_iter().flatten() {
                pick(item, &mut links);
            }
        }
    }
    if links.is_empty() {
        if let Ok((200, d)) = get_json_lenient(http, &format!("{PUBLIC}/movies/{id}"), &[("Referer", REFERER)]).await {
            pick(&d, &mut links);
        }
    }
    links
}

/// The media's metadata from the page's `v8.movie`.
fn metadata(store: &Value, id: &str, url: &str) -> Media {
    let info = &store["v8"]["movie"];
    let ts = jnum(info, &["startedAt", "time"]).map(|n| (n / 1000.0) as i64);
    let ch = &info["channel"]["user"];
    let tags = store["movieStore"]["tags"].as_array().into_iter().flatten().filter_map(|t| clean(t.as_str().map(str::to_string))).collect();
    Media {
        id: id.to_string(),
        title: clean(jstr(info, &["title"])).unwrap_or_else(|| id.to_string()),
        extractor: "mellowfan".into(),
        webpage_url: url.to_string(),
        description: clean(jstr(info, &["introduction"])),
        duration: jnum(info, &["playTime", "value"]).map(|n| n / 1000.0),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        view_count: jnum(info, &["totalViews"]).map(|n| n as u64),
        channel: clean(jstr(ch, &["name"])),
        channel_id: jstr(ch, &["id"]),
        uploader: clean(jstr(ch, &["name"])),
        uploader_id: jstr(ch, &["id"]),
        thumbnail: jstr(info, &["lThumbnailUrl"]).or_else(|| jstr(info, &["thumbnailUrl"])),
        tags,
        ..Default::default()
    }
}

/// What the media needs that the viewer lacks, if it says so (premium, a channel membership, a PPV ticket).
fn needs(store: &Value) -> Option<&'static str> {
    let info = &store["v8"]["movie"];
    let target = info["targetMembers"].as_array().into_iter().flatten().find_map(|t| t["type"].as_str().filter(|s| !s.is_empty()));
    if info["publicType"].as_str() == Some("premium") {
        Some("a premium membership")
    } else if target == Some("subscription") {
        Some("a channel subscription")
    } else if target == Some("ppv") {
        Some("a PPV purchase")
    } else {
        None
    }
}

async fn movie(http: &Http, url: &str, id: &str, live_page: bool) -> Result<Extracted> {
    let (status, _, html) = super::common::get_text_status(http, url, &[]).await?;
    let store = page_store(&html).ok_or_else(|| {
        if status == 404 { ExtractError::unavailable("OPENREC: this video is no longer available") } else { ExtractError::parse("OPENREC: no page data") }
    })?;
    if store["movieStore"]["notFound"].as_bool() == Some(true) {
        return Err(ExtractError::unavailable("OPENREC: this video is no longer available"));
    }
    let mut media = metadata(&store, id, url);
    media.extractor = if live_page { "mellowfan" } else { "mellowfan:movie" }.into();
    let status = jstr(&store["v8"]["movie"], &["onAirStatus"]).unwrap_or_default();
    if live_page && status == "COMING_UP" {
        let when = jstr(&store["movieStore"], &["willStartAt"]).map(|w| format!(" (scheduled for {w})")).unwrap_or_default();
        return Err(ExtractError::new("NOT_LIVE", format!("OPENREC: this livestream has not started yet{when}")));
    }
    let is_live = live_page && status == "LIVE_STREAMING";
    let links = hls_links(http, id).await;
    if links.is_empty() {
        if let Some(n) = needs(&store) {
            return Err(ExtractError::login(format!("OPENREC: this content requires {n} (pass --cookies)")));
        }
        return Err(ExtractError::unavailable("OPENREC: no stream for this video"));
    }
    for (i, l) in links.iter().enumerate() {
        let mut f = Format::hls(if l.contains("-audio") { "hls-audio" } else if i == 0 { "hls" } else { "hls-trial" }, l).header("Referer", REFERER);
        if l.contains("-audio") {
            f = f.audio_only("aac");
        }
        media.formats.push(f);
    }
    media.http_headers.insert("Referer".into(), REFERER.into());
    if is_live {
        media.is_live = Some(true);
    }
    if let Some(start) = media.timestamp {
        let info = &store["v8"]["movie"];
        let mut chs: Vec<(f64, String)> = info["chapters"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| Some((jnum(c, &["chapterAt", "time"])? / 1000.0 - start as f64, clean(jstr(c, &["title"])).unwrap_or_default())))
            .collect();
        chs.sort_by(|a, b| a.0.total_cmp(&b.0));
        let end = media.duration.unwrap_or(0.0);
        for (i, (s, t)) in chs.iter().enumerate() {
            let e = chs.get(i + 1).map(|n| n.0).unwrap_or(end);
            media.chapters.push(Chapter { start_time: *s, end_time: e, title: t.clone() });
        }
    }
    Ok(Extracted::Video(media))
}

async fn capture(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let (_, html) = http.get_text(url, &[]).await?;
    let store = page_store(&html).ok_or_else(|| ExtractError::parse("OPENREC: no page data"))?;
    let cap = &store["capture"];
    let src = jstr(cap, &["source"]).filter(|u| u.starts_with("http")).ok_or_else(|| ExtractError::unavailable("OPENREC: this capture has no stream"))?;
    let ts = jstr(cap, &["publishedAt"]).and_then(|t| unix_from_iso(&t));
    let ch = &store["movie"]["channel"];
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title: clean(jstr(cap, &["title"])).unwrap_or_else(|| id.to_string()),
        extractor: "mellowfan:capture".into(),
        webpage_url: url.to_string(),
        duration: jnum(cap, &["endTime"]).zip(jnum(cap, &["startTime"])).map(|(e, s)| e - s),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        channel: clean(jstr(ch, &["name"])),
        channel_id: jstr(ch, &["id"]),
        uploader: clean(jstr(ch, &["name"])),
        thumbnail: jstr(cap, &["thumbnailUrl"]),
        formats: vec![Format::hls("hls", &src).header("Referer", REFERER)],
        http_headers: [("Referer".to_string(), REFERER.to_string())].into(),
        ..Default::default()
    }))
}

fn movie_entry(id: &str, live: bool, title: Option<String>) -> Entry {
    Entry { url: format!("{BASE}/{}/{id}", if live { "live" } else { "movie" }), id: Some(id.to_string()), title, ..Default::default() }
}

/// A playlist page's entries from its page data (`playlistContents`), or the signed-in API's answer.
fn playlist_entries(store: &Value) -> (Option<String>, Vec<Entry>) {
    let s = &store["state"];
    let mut out = Vec::new();
    for c in s["playlistContents"].as_array().into_iter().flatten() {
        if let Some(id) = jstr(&c["movie"], &["id"]) {
            let live = c["movie"]["isLive"].as_bool() == Some(true) || c["movie"]["onAirStatus"].as_str() == Some("LIVE_STREAMING");
            out.push(movie_entry(&id, live, clean(jstr(&c["movie"], &["title"]))));
        } else if let Some(id) = jstr(&c["capture"], &["id"]) {
            out.push(Entry { url: format!("{BASE}/capture/{id}"), id: Some(id), title: clean(jstr(&c["capture"], &["title"])), ..Default::default() });
        }
    }
    (clean(jstr(&s["playlist"], &["title"])), out)
}

async fn playlist(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let h = api_headers(http);
    let hr: Vec<(&str, &str)> = h.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let mut title = None;
    let mut entries = Vec::new();
    if hr.len() > 1 {
        if let Ok((200, me)) = get_json_lenient(http, &format!("{API}/users/me/playlists/{id}"), &hr).await {
            if let Some(items) = me["data"]["items"].as_array().and_then(|a| a.iter().find(|i| i.is_object())) {
                title = clean(jstr(items, &["title"]));
                for m in items["playlist_movies"].as_array().into_iter().flatten() {
                    if let Some(mid) = jstr(&m["movie"], &["id"]) {
                        entries.push(movie_entry(&mid, m["movie"]["is_live"].as_bool() == Some(true), clean(jstr(&m["movie"], &["title"]))));
                    }
                }
                for c in items["playlist_captures"].as_array().into_iter().flatten() {
                    if let Some(cid) = jstr(&c["capture_relation"]["capture"], &["id"]) {
                        entries.push(Entry { url: format!("{BASE}/capture/{cid}"), id: Some(cid), ..Default::default() });
                    }
                }
            }
        }
    }
    if entries.is_empty() {
        let (_, html) = http.get_text(url, &[]).await?;
        let store = page_store(&html).ok_or_else(|| ExtractError::parse("OPENREC: no page data"))?;
        (title, entries) = playlist_entries(&store);
    }
    Ok(Extracted::Playlist(Playlist {
        id: id.to_string(),
        title: title.unwrap_or_else(|| id.to_string()),
        extractor: "mellowfan:playlist".into(),
        webpage_url: url.to_string(),
        entries,
        ..Default::default()
    }))
}

/// Entries of a public search answer (`search-movies` or `search-captures`).
fn search_entries(items: &Value, kind: &str) -> Vec<Entry> {
    items
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|it| {
            if kind == "capture" {
                let id = jstr(it, &["id"]).or_else(|| jstr(&it["capture"], &["id"]))?;
                Some(Entry { url: format!("{BASE}/capture/{id}"), id: Some(id), title: clean(jstr(it, &["title"])), ..Default::default() })
            } else {
                let id = jstr(it, &["id"])?;
                let live = jstr(it, &["movie_type"]).as_deref() == Some("1") || it["is_live"].as_bool() == Some(true);
                Some(movie_entry(&id, live, clean(jstr(it, &["title"]))))
            }
        })
        .collect()
}

async fn paged(http: &Http, base: &str, kind: &str) -> Result<Vec<Entry>> {
    let mut out: Vec<Entry> = Vec::new();
    for page in 1..=100 {
        let v = http.get_json(&format!("{base}&page={page}"), &[("Referer", REFERER)]).await?;
        let got = search_entries(&v, kind);
        let n = got.len();
        let before = out.len();
        for e in got {
            if !out.iter().any(|o| o.url == e.url) {
                out.push(e);
            }
        }
        if n == 0 || out.len() == before {
            break;
        }
    }
    Ok(out)
}

async fn channel(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let base = format!("{PUBLIC}/search-movies?channel_ids={}&include_live=true&include_upload=true&onair_status=2&include_deleted=true&sort=published_at", enc(id));
    let entries = paged(http, &base, "movie").await?;
    let title = http
        .get_text(url, &[])
        .await
        .ok()
        .and_then(|(_, html)| page_store(&html))
        .and_then(|s| clean(jstr(&s["state"]["_channel"]["user"], &["name"])))
        .unwrap_or_else(|| id.to_string());
    Ok(Extracted::Playlist(Playlist { id: id.to_string(), title, extractor: "mellowfan:channel".into(), webpage_url: url.to_string(), entries, ..Default::default() }))
}

async fn search(http: &Http, url: &str, ch: &str, kind: Option<String>) -> Result<Extracted> {
    let q = query_param(url, "search_query").filter(|q| !q.is_empty()).ok_or_else(|| ExtractError::parse("OPENREC: a channel search link needs ?search_query="))?;
    let kinds: Vec<String> = match kind {
        Some(k) => vec![k],
        None => vec!["capture".into(), "movie".into()],
    };
    let mut entries = Vec::new();
    for k in &kinds {
        let base = format!("{PUBLIC}/search-{k}s?channel_ids={}&search_query={}", enc(ch), enc(&q));
        entries.extend(paged(http, &base, k).await?);
    }
    let mut title = format!("{ch}:{q}");
    if kinds.len() == 1 {
        title.push(':');
        title.push_str(&kinds[0]);
    }
    Ok(Extracted::Playlist(Playlist { id: ch.to_string(), title, extractor: "mellowfan:channel:search".into(), webpage_url: url.to_string(), entries, ..Default::default() }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match page(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Page::Live(id) => movie(http, url, &id, true).await,
        Page::Movie(id) => movie(http, url, &id, false).await,
        Page::Capture(id) => capture(http, url, &id).await,
        Page::Playlist(id) => playlist(http, url, &id).await,
        Page::Channel(id) => channel(http, url, &id).await,
        Page::Search(ch, kind) => search(http, url, &ch, kind).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links() {
        assert_eq!(page("https://www.openrec.tv/live/e2zwj0mp6ro"), Some(Page::Live("e2zwj0mp6ro".into())));
        assert_eq!(page("https://www.mellow-fan.com/movie/e5rk9k4o6zv"), Some(Page::Movie("e5rk9k4o6zv".into())));
        assert_eq!(page("https://www.mellow-fan.com/capture/l2q00vxl8q8"), Some(Page::Capture("l2q00vxl8q8".into())));
        assert_eq!(page("https://www.mellow-fan.com/user/DbD_BPF/playlist/j59svruhtua2z8t"), Some(Page::Playlist("j59svruhtua2z8t".into())));
        assert_eq!(page("https://www.mellow-fan.com/user/OPENRECPARK"), Some(Page::Channel("OPENRECPARK".into())));
        assert_eq!(
            page("https://www.mellow-fan.com/user/ofurekodesu/search/movie?search_query=%E3%82%A2"),
            Some(Page::Search("ofurekodesu".into(), Some("movie".into())))
        );
        assert_eq!(page("https://www.mellow-fan.com/user/indegnasen/search?search_query=x"), Some(Page::Search("indegnasen".into(), None)));
        assert!(page("https://www.mellow-fan.com/user/OPENRECPARK/").is_none());
        assert!(!matches("https://www.mellow-fan.com/"));
    }

    #[test]
    fn page_data() {
        let html = r#"<script>window.pageStore=JSON.parse(decodeURIComponent("%7B%22v8%22%3A%7B%22movie%22%3A%7B%22title%22%3A%22%E3%81%82%22%7D%7D%7D"))</script>"#;
        assert_eq!(page_store(html).unwrap()["v8"]["movie"]["title"], "あ");
        let html = r#"<script>window.pageStore = {"v8":{"movie":{"title":"x","publicType":"premium","targetMembers":[]}}};</script>"#;
        let s = page_store(html).unwrap();
        assert_eq!(needs(&s), Some("a premium membership"));
        let s = json!({"state": {"playlist": {"title": "BPF"}, "playlistContents": [{"movie": {"id": "ykz00newyzw", "title": "Gero", "onAirStatus": "ARCHIVE"}}]}});
        let (t, e) = playlist_entries(&s);
        assert_eq!(t.as_deref(), Some("BPF"));
        assert_eq!(e[0].url, "https://www.mellow-fan.com/movie/ykz00newyzw");
        let e = search_entries(&json!([{"id": "a1", "movie_type": "1"}, {"id": "b2", "movie_type": "2"}]), "movie");
        assert_eq!(e[0].url, "https://www.mellow-fan.com/live/a1");
        assert_eq!(e[1].url, "https://www.mellow-fan.com/movie/b2");
    }
}
