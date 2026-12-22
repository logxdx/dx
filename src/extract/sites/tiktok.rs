//! TikTok videos (`tiktok.com/@<user>/video/<id>`, `/share/video/<id>`, `/embed/<id>`, `tiktokv.com/share/...`,
//! `vm.tiktok.com/<code>`, `vt.` and `tiktok.com/t/` short links): the page's rehydration data holds the video's play
//! links, which only answer with the cookies the page set, so those go with every format. When TikTok answers with a
//! bot check instead, pass `--cookies` from a browser session. Also, as yt-dlp's TikTok extractors: a user's videos
//! (`tiktok.com/@<user>`, `tiktokuser:<secUid>`), a collection (`/@<user>/collection/<name>-<id>`), a live stream
//! (`/@<user>/live`, `m.tiktok.com/share/live/<room>`), and Douyin videos (`douyin.com/video/<id>`).

use crate::extract::util::{date_from_unix, enc, host, jnum, jstr, path_parts, title_from_text};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

#[derive(Debug, PartialEq)]
enum Kind {
    /// A video page (or short link) fetched as it is.
    Page,
    /// A video known by id only (`/share/video/<id>`, `/embed/<id>`, `/@/video/<id>`).
    Id(String),
    User(String),
    SecUid(String),
    Collection { user: String, name: String, id: String },
    Live { user: Option<String>, room: Option<String> },
    Douyin(String),
}

fn kind(url: &str) -> Option<Kind> {
    if let Some(sec) = url.strip_prefix("tiktokuser:") {
        return (!sec.is_empty() && sec.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.')).then(|| Kind::SecUid(sec.to_string()));
    }
    let h = host(url);
    let p = path_parts(url);
    let p: Vec<&str> = p.iter().map(String::as_str).collect();
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let user_ok = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.' || b == b'-');
    match (h.as_str(), p.as_slice()) {
        ("vm.tiktok.com" | "vt.tiktok.com", [_, ..]) => Some(Kind::Page),
        ("douyin.com", ["video", id, ..]) if digits(id) => Some(Kind::Douyin(id.to_string())),
        ("tiktok.com" | "tiktokv.com", ["share", "video", id, ..]) if digits(id) => Some(Kind::Id(id.to_string())),
        ("tiktok.com" | "tiktokv.com", ["embed", id, ..] | ["embed", "v2", id, ..]) if digits(id) => Some(Kind::Id(id.to_string())),
        ("tiktok.com", ["share", "live", room, ..]) if digits(room) => Some(Kind::Live { user: None, room: Some(room.to_string()) }),
        ("tiktok.com", ["t", code, ..]) if code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') => Some(Kind::Page),
        ("tiktok.com", ["v", _, ..]) => Some(Kind::Page),
        ("tiktok.com", ["@", "video", id, ..]) if digits(id) => Some(Kind::Id(id.to_string())),
        ("tiktok.com", [u, "video" | "photo", id, ..]) if u.starts_with('@') && digits(id) => Some(Kind::Page),
        ("tiktok.com", [u, "live", ..]) if u.len() > 1 && u.starts_with('@') && user_ok(&u[1..]) => {
            Some(Kind::Live { user: Some(u[1..].to_string()), room: None })
        }
        ("tiktok.com", [u, "collection", slug]) if u.starts_with('@') && user_ok(&u[1..]) => {
            let (name, id) = slug.rsplit_once('-')?;
            (digits(id) && !name.is_empty()).then(|| Kind::Collection { user: u[1..].to_string(), name: name.to_string(), id: id.to_string() })
        }
        ("tiktok.com", [u]) if u.len() > 1 && u.starts_with('@') && user_ok(&u[1..]) => Some(Kind::User(u[1..].to_string())),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn data_script(html: &str) -> Option<Value> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r#"(?s)<script[^>]+id="(?:__UNIVERSAL_DATA_FOR_REHYDRATION__|SIGI_STATE|sigi-persisted-data)"[^>]*>(.*?)</script>"#).unwrap()
    });
    serde_json::from_str(re.captures(html)?.get(1)?.as_str()).ok()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Page => video_page(http, url).await,
        Kind::Id(id) => video_page(http, &format!("https://www.tiktok.com/@_/video/{id}")).await,
        Kind::User(name) => user(http, url, Some(&name), None).await,
        Kind::SecUid(sec) => user(http, url, None, Some(sec)).await,
        Kind::Collection { user, name, id } => collection(http, url, &user, &name, &id).await,
        Kind::Live { user, room } => live(http, url, user, room).await,
        Kind::Douyin(id) => douyin(http, &id).await,
    }
}

/// Query parameters the web app sends with its API calls.
fn web_query(extra: &[(&str, &str)]) -> String {
    let device = 7_250_000_000_000_000_000u64 + (std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0) % 75_099_899_999_994_577);
    let device = device.to_string();
    let mut q: Vec<(&str, &str)> = vec![
        ("aid", "1988"),
        ("app_language", "en"),
        ("app_name", "tiktok_web"),
        ("browser_language", "en-US"),
        ("browser_name", "Mozilla"),
        ("browser_online", "true"),
        ("browser_platform", "Win32"),
        ("browser_version", "5.0 (Windows)"),
        ("channel", "tiktok_web"),
        ("cookie_enabled", "true"),
        ("device_id", &device),
        ("device_platform", "web_pc"),
        ("focus_state", "true"),
        ("history_len", "2"),
        ("is_fullscreen", "false"),
        ("is_page_visible", "true"),
        ("language", "en"),
        ("os", "windows"),
        ("priority_region", ""),
        ("referer", ""),
        ("region", "US"),
        ("screen_height", "1080"),
        ("screen_width", "1920"),
        ("tz_name", "UTC"),
        ("webcast_language", "en"),
    ];
    q.extend_from_slice(extra);
    q.iter().map(|(k, v)| format!("{k}={}", enc(v))).collect::<Vec<_>>().join("&")
}

/// The playlist entry of an `itemList` item.
fn entry_of(v: &Value, fallback_user: &str) -> Option<Entry> {
    let id = jstr(v, &["id"])?;
    let author = jstr(v, &["author", "uniqueId"]).filter(|a| !a.is_empty()).unwrap_or_else(|| fallback_user.to_string());
    Some(Entry {
        url: format!("https://www.tiktok.com/@{author}/video/{id}"),
        title: jstr(v, &["desc"]).and_then(|d| title_from_text(&d, 80)),
        duration: jnum(v, &["video", "duration"]),
        uploader: jstr(v, &["author", "uniqueId"]),
        id: Some(id),
    })
}

/// Where TikTok is banned (India, for one) every page redirects to `/<country>/about`.
fn geo_check(landed: &str) -> Result<()> {
    let p = path_parts(landed);
    if p.last().map(String::as_str) == Some("about") && !p.iter().any(|s| s == "video") {
        return Err(ExtractError::new("GEO_BLOCKED", format!("TikTok is not available from this network (sent to {landed}); use --proxy")));
    }
    Ok(())
}

/// A web API answer; an empty one is TikTok's bot check.
async fn api_json(http: &Http, url: &str) -> Result<Value> {
    let (landed, body) = http.get_text(url, &[("Referer", "https://www.tiktok.com/")]).await?;
    geo_check(&landed)?;
    if body.trim().is_empty() {
        return Err(ExtractError::blocked("tiktok.com"));
    }
    serde_json::from_str(&body).map_err(|e| ExtractError::parse(format!("TikTok API: not JSON ({e})")))
}

/// The `webapp.user-detail` of a profile page.
async fn user_detail(http: &Http, name: &str) -> Result<Value> {
    let (landed, html) = http.get_text(&format!("https://www.tiktok.com/@{name}"), &[]).await?;
    geo_check(&landed)?;
    let data = data_script(&html).ok_or_else(|| {
        if html.contains("id=\"cs\"") || html.contains("Please wait") {
            ExtractError::blocked("tiktok.com")
        } else {
            ExtractError::parse("TikTok profile page without data")
        }
    })?;
    Ok(data["__DEFAULT_SCOPE__"]["webapp.user-detail"].clone())
}

async fn user(http: &Http, url: &str, name: Option<&str>, sec: Option<String>) -> Result<Extracted> {
    let sec = match (sec, name) {
        (Some(s), _) => s,
        (None, Some(n)) => {
            let d = user_detail(http, n).await?;
            let count = jnum(&d, &["userInfo", "stats", "videoCount"]).or_else(|| jnum(&d, &["userInfo", "statsV2", "videoCount"]));
            if count.unwrap_or(0.0) == 0.0 && jnum(&d, &["statusCode"]) == Some(10222.0) {
                return Err(ExtractError::login("TikTok: this account is private (pass --cookies from an account that follows it)"));
            }
            if count == Some(0.0) {
                return Err(ExtractError::unavailable("TikTok: this account has no videos"));
            }
            jstr(&d, &["userInfo", "user", "secUid"]).ok_or_else(|| {
                ExtractError::new("NOT_FOUND", format!("TikTok: no user {n} (or the profile page hid its id; try tiktokuser:<secUid>)"))
            })?
        }
        (None, None) => return Err(ExtractError::unsupported(url)),
    };
    let display = name.map(str::to_string).unwrap_or_else(|| sec.clone());
    let mut entries: Vec<Entry> = Vec::new();
    let mut cursor = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0);
    for _ in 0..500 {
        let c = cursor.to_string();
        let q = web_query(&[("count", "15"), ("cursor", &c), ("from_page", "user"), ("secUid", &sec), ("type", "1"), ("verifyFp", "verify_dx")]);
        let d = api_json(http, &format!("https://www.tiktok.com/api/creator/item_list/?{q}")).await?;
        let mut fresh = 0;
        for v in d["itemList"].as_array().into_iter().flatten() {
            if let Some(e) = entry_of(v, &display) {
                if !entries.iter().any(|x| x.id == e.id) {
                    entries.push(e);
                    fresh += 1;
                }
            }
        }
        let last = d["itemList"].as_array().and_then(|l| l.last()).and_then(|v| jnum(v, &["createTime"])).map(|t| (t * 1000.0) as i64);
        let old = cursor;
        cursor = match last {
            Some(t) if t != old => t,
            // Nothing posted in this stretch: look a week further back.
            _ => old - 7 * 86_400_000,
        };
        if cursor < 1_472_706_000_000 || d["hasMorePrevious"].as_bool() != Some(true) || (fresh == 0 && last.is_some()) {
            break;
        }
    }
    if entries.is_empty() && name.is_none() {
        return Err(ExtractError::login("TikTok: this account is private or all its videos are (pass --cookies from an account with access)"));
    }
    Ok(Extracted::Playlist(Playlist {
        id: sec,
        title: display.clone(),
        extractor: "tiktok:user".into(),
        webpage_url: url.to_string(),
        uploader: name.map(str::to_string),
        entries,
    }))
}

async fn collection(http: &Http, url: &str, user: &str, name: &str, id: &str) -> Result<Extracted> {
    let mut entries: Vec<Entry> = Vec::new();
    let mut cursor = 0;
    for _ in 0..200 {
        let c = cursor.to_string();
        let q = [("aid", "1988"), ("collectionId", id), ("count", "30"), ("cursor", c.as_str()), ("sourceType", "113")]
            .iter()
            .map(|(k, v)| format!("{k}={}", enc(v)))
            .collect::<Vec<_>>()
            .join("&");
        let d = api_json(http, &format!("https://www.tiktok.com/api/collection/item_list/?{q}")).await?;
        for v in d["itemList"].as_array().into_iter().flatten() {
            if let Some(e) = entry_of(v, "_") {
                if !entries.iter().any(|x| x.id == e.id) {
                    entries.push(e);
                }
            }
        }
        if d["hasMore"].as_bool() != Some(true) {
            break;
        }
        cursor += 30;
    }
    if entries.is_empty() {
        return Err(ExtractError::unavailable("TikTok: this collection is empty or private"));
    }
    Ok(Extracted::Playlist(Playlist {
        id: id.to_string(),
        title: format!("{user}-{name}"),
        extractor: "tiktok:collection".into(),
        webpage_url: url.to_string(),
        uploader: Some(user.to_string()),
        entries,
    }))
}

/// The formats of a live room's `stream_url`.
fn live_formats(info: &Value) -> Vec<Format> {
    const ORDER: [&str; 10] = ["SD1", "ld", "SD2", "sd", "HD1", "hd", "FULL_HD1", "uhd", "ORIGION", "origin"];
    let rank = |q: &str| ORDER.iter().position(|x| *x == q).map(|i| i as i32).unwrap_or(-1);
    let su = &info["stream_url"];
    let mut out: Vec<Format> = Vec::new();
    let parse = |s: Option<String>| s.and_then(|s| serde_json::from_str::<Value>(&s).ok()).unwrap_or(Value::Null);
    let sdk = parse(jstr(su, &["live_core_sdk_data", "pull_data", "stream_data"]));
    for (q, stream) in sdk["data"].as_object().into_iter().flatten() {
        let params = parse(jstr(stream, &["main", "sdk_params"]));
        let res = jstr(&params, &["resolution"]).unwrap_or_default();
        let (w, h) = res.split_once('x').map(|(w, h)| (w.parse().ok(), h.parse().ok())).unwrap_or((None, None));
        let dress = |mut f: Format| {
            f.vcodec = jstr(&params, &["VCodec"]);
            f.tbr = jnum(&params, &["vbitrate"]).map(|b| b / 1000.0);
            f.width = w;
            f.height = h;
            f.preference = Some(rank(q));
            f
        };
        if let Some(u) = jstr(stream, &["main", "flv"]).filter(|u| u.starts_with("http")) {
            out.push(dress(Format::http(&format!("flv-{q}"), &u, "flv")));
        }
        if let Some(u) = jstr(stream, &["main", "hls"]).filter(|u| u.starts_with("http")) {
            out.push(dress(Format::hls(&format!("hls-{q}"), &u)));
        }
    }
    if let Some(u) = jstr(su, &["hls_pull_url"]).filter(|u| u.starts_with("http")) {
        let mut f = Format::hls("hls-pull", &u);
        f.preference = Some(rank("ORIGION"));
        out.push(f);
    }
    for (q, u) in su["flv_pull_url"].as_object().into_iter().flatten() {
        let Some(u) = u.as_str().filter(|u| u.starts_with("http")) else { continue };
        if out.iter().any(|f| f.url == u) {
            continue;
        }
        let mut f = Format::http(&format!("flv-{}", q.to_ascii_lowercase()), u, "flv");
        f.preference = Some(rank(q));
        out.push(f);
    }
    out
}

async fn live(http: &Http, url: &str, user: Option<String>, room: Option<String>) -> Result<Extracted> {
    let mut room = room;
    let mut user = user;
    if room.is_none() {
        if let Some(u) = &user {
            match user_detail(http, u).await {
                Ok(d) => room = jstr(&d, &["userInfo", "user", "roomId"]).filter(|r| !r.is_empty()),
                Err(e) if e.code == "GEO_BLOCKED" => return Err(e),
                Err(_) => {}
            }
        }
    }
    if room.is_none() || user.is_none() {
        if let Ok((landed, html)) = http.get_text(url, &[]).await {
            geo_check(&landed)?;
            if let Some(data) = data_script(&html) {
                let u = &data["LiveRoom"]["liveRoomUserInfo"]["user"];
                room = room.or_else(|| jstr(u, &["roomId"]).filter(|r| !r.is_empty()));
                user = user.or_else(|| jstr(u, &["uniqueId"]));
            }
        }
    }
    let room = room.ok_or_else(|| ExtractError::new("NOT_LIVE", format!("TikTok: {} is not live now", user.as_deref().unwrap_or("this user"))))?;
    let d = http.get_json(&format!("https://webcast.tiktok.com/webcast/room/info/?aid=1988&room_id={room}"), &[("Referer", "https://www.tiktok.com/")]).await?;
    let info = &d["data"];
    if jnum(info, &["status"]) != Some(2.0) {
        return Err(ExtractError::new("NOT_LIVE", format!("TikTok: {} is not live now", user.as_deref().unwrap_or("this stream"))));
    }
    let formats = live_formats(info);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("TikTok: the live stream has no playable link"));
    }
    let uploader = jstr(info, &["owner", "display_id"]).or(user);
    Ok(Extracted::Video(Media {
        id: room.clone(),
        title: jstr(info, &["title"]).filter(|t| !t.is_empty()).or_else(|| uploader.clone()).unwrap_or_else(|| format!("TikTok live {room}")),
        extractor: "tiktok:live".into(),
        webpage_url: match &uploader {
            Some(u) => format!("https://www.tiktok.com/@{u}/live"),
            None => url.to_string(),
        },
        uploader,
        uploader_id: jstr(info, &["owner", "id_str"]),
        channel: jstr(info, &["owner", "nickname"]),
        is_live: Some(true),
        formats,
        ..Default::default()
    }))
}

/// The formats of an app-API `aweme_detail` (Douyin).
fn aweme_formats(v: &Value) -> Vec<Format> {
    let mut out: Vec<Format> = Vec::new();
    let mut add = |addr: &Value, id: &str, vcodec: &str, tbr: Option<f64>, pref: i32| {
        for u in addr["url_list"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            if out.iter().any(|f| f.url == u) {
                continue;
            }
            let mut f = Format::http(id, u, "mp4");
            f.vcodec = Some(vcodec.into());
            f.width = jnum(addr, &["width"]).map(|x| x as u32).filter(|x| *x > 0);
            f.height = jnum(addr, &["height"]).map(|x| x as u32).filter(|x| *x > 0);
            f.filesize = jnum(addr, &["data_size"]).map(|x| x as u64);
            f.tbr = tbr;
            f.preference = Some(if u.contains("aweme/v1") { pref - 1 } else { pref });
            out.push(f);
        }
    };
    let h265 = |x: &Value| x["is_bytevc1"].as_i64().unwrap_or(0) == 1 || x["is_h265"].as_i64().unwrap_or(0) == 1;
    add(&v["play_addr"], "play_addr", if h265(v) { "h265" } else { "h264" }, None, 0);
    add(&v["download_addr"], "download_addr", "h264", None, if v["has_watermark"].as_bool() == Some(true) { -2 } else { -1 });
    add(&v["play_addr_h264"], "play_addr_h264", "h264", None, 0);
    for b in v["bit_rate"].as_array().into_iter().flatten() {
        let id = jstr(b, &["gear_name"]).unwrap_or_else(|| "bitrate".into());
        add(&b["play_addr"], &id, if h265(b) { "h265" } else { "h264" }, jnum(b, &["bit_rate"]).map(|x| x / 1000.0), 0);
    }
    out
}

async fn douyin(http: &Http, id: &str) -> Result<Extracted> {
    let headers = [("Referer", "https://www.douyin.com/")];
    let d = match http.get_json(&format!("https://www.douyin.com/aweme/v1/web/aweme/detail/?aweme_id={id}"), &headers).await {
        Ok(d) => d,
        Err(e) if matches!(e.code, "EXTRACT_FAILED" | "HTTP_FORBIDDEN") => Value::Null,
        Err(e) => return Err(e),
    };
    let a = &d["aweme_detail"];
    if !a.is_object() {
        return Err(ExtractError::login(
            "Douyin answers only a browser that has visited it: pass --cookies from a douyin.com session (signed in or not)",
        ));
    }
    let formats = aweme_formats(&a["video"]);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Douyin returned no playable file for this video"));
    }
    let desc = jstr(a, &["desc"]).unwrap_or_default();
    let ts = jnum(a, &["create_time"]).map(|t| t as i64);
    let dur = jnum(&a["video"], &["duration"]).map(|ms| ms / 1000.0).or_else(|| jnum(&a["music"], &["duration"]));
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title: title_from_text(&desc, 72).unwrap_or_else(|| format!("Douyin video #{id}")),
        extractor: "douyin".into(),
        webpage_url: format!("https://www.douyin.com/video/{id}"),
        uploader: jstr(a, &["author", "unique_id"]).filter(|u| !u.is_empty()),
        uploader_id: jstr(a, &["author", "uid"]),
        channel: jstr(a, &["author", "nickname"]),
        channel_id: jstr(a, &["author", "sec_uid"]),
        description: (!desc.is_empty()).then_some(desc),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: dur,
        view_count: jnum(a, &["statistics", "play_count"]).map(|x| x as u64),
        like_count: jnum(a, &["statistics", "digg_count"]).map(|x| x as u64),
        thumbnail: a["video"]["cover"]["url_list"].as_array().and_then(|l| l.first()).and_then(Value::as_str).map(str::to_string),
        http_headers: [("Referer".to_string(), "https://www.douyin.com/".to_string())].into(),
        formats,
        ..Default::default()
    }))
}

async fn video_page(http: &Http, url: &str) -> Result<Extracted> {
    let (page, html, set_cookies) = http.get_with_cookies(url, &[]).await?;
    // Where TikTok is banned (India, for one) every page redirects to `/<country>/about`.
    let landed = path_parts(&page);
    if landed.last().map(String::as_str) == Some("about") && !landed.iter().any(|s| s == "video") {
        return Err(ExtractError::new("GEO_BLOCKED", format!("TikTok is not available from this network (sent to {page}); use --proxy")));
    }
    let data = data_script(&html).ok_or_else(|| {
        if html.contains("id=\"cs\"") || html.contains("Please wait") {
            ExtractError::new("BLOCKED", "TikTok answered with a bot check; pass --cookies from a browser session that has opened tiktok.com")
        } else {
            ExtractError::parse("TikTok page without video data")
        }
    })?;
    let detail = &data["__DEFAULT_SCOPE__"]["webapp.video-detail"];
    let item = if detail.is_object() {
        if let Some(code) = detail["statusCode"].as_i64().filter(|c| *c != 0) {
            let msg = jstr(detail, &["statusMsg"]).unwrap_or_else(|| format!("status {code}"));
            return Err(ExtractError::unavailable(format!("TikTok: {msg}")));
        }
        detail["itemInfo"]["itemStruct"].clone()
    } else {
        // The older SIGI layout: ItemModule keyed by id.
        data["ItemModule"].as_object().and_then(|m| m.values().next().cloned()).unwrap_or(Value::Null)
    };
    let id = jstr(&item, &["id"]).ok_or_else(|| ExtractError::parse("TikTok page without the video"))?;
    let v = &item["video"];
    if item["imagePost"].is_object() && jstr(v, &["playAddr"]).is_none() {
        return Err(ExtractError::unavailable("this TikTok post is a photo slideshow, not a video"));
    }

    // Media links are tied to the page's cookies, user agent and referer.
    let mut cookie = set_cookies.join("; ");
    if let Some(user) = http.cookie_header(&page) {
        cookie = if cookie.is_empty() { user } else { format!("{user}; {cookie}") };
    }
    let dress = |f: Format| {
        let f = f.header("Referer", "https://www.tiktok.com/").header("User-Agent", &http.user_agent);
        if cookie.is_empty() { f } else { f.header("Cookie", &cookie) }
    };
    let mut formats = Vec::new();
    for b in v["bitrateInfo"].as_array().into_iter().flatten() {
        let Some(u) = b.pointer("/PlayAddr/UrlList").and_then(Value::as_array).and_then(|l| l.last()).and_then(Value::as_str) else { continue };
        let mut f = Format::http(&jstr(b, &["GearName"]).unwrap_or_else(|| "play".into()), u, "mp4");
        f.width = jnum(b, &["PlayAddr", "Width"]).map(|x| x as u32);
        f.height = jnum(b, &["PlayAddr", "Height"]).map(|x| x as u32);
        f.filesize = jnum(b, &["PlayAddr", "DataSize"]).map(|x| x as u64);
        f.tbr = jnum(b, &["Bitrate"]).map(|x| x / 1000.0);
        f.vcodec = jstr(b, &["CodecType"]).map(|c| if c.contains("265") || c.contains("hevc") { "h265".into() } else { "h264".into() });
        formats.push(dress(f));
    }
    if let Some(u) = jstr(v, &["playAddr"]) {
        let mut f = Format::http("play", &u, "mp4");
        f.width = jnum(v, &["width"]).map(|x| x as u32);
        f.height = jnum(v, &["height"]).map(|x| x as u32);
        f.tbr = jnum(v, &["bitrate"]).map(|x| x / 1000.0);
        f.preference = Some(-1);
        formats.push(dress(f));
    }
    if let Some(u) = jstr(v, &["downloadAddr"]) {
        let mut f = Format::http("download", &u, "mp4");
        f.format_note = Some("watermarked".into());
        f.preference = Some(-2);
        formats.push(dress(f));
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("TikTok returned no playable file for this video"));
    }
    let desc = jstr(&item, &["desc"]).unwrap_or_default();
    let ts = jnum(&item, &["createTime"]).map(|t| t as i64);
    let user = jstr(&item, &["author", "uniqueId"]).or_else(|| jstr(&item, &["author"]));
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: title_from_text(&desc, 80).unwrap_or_else(|| format!("TikTok video #{id}")),
        extractor: "tiktok".into(),
        webpage_url: format!("https://www.tiktok.com/@{}/video/{id}", user.clone().unwrap_or_else(|| "_".into())),
        uploader: user,
        uploader_id: jstr(&item, &["author", "id"]),
        channel: jstr(&item, &["author", "nickname"]),
        description: (!desc.is_empty()).then_some(desc),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jnum(v, &["duration"]),
        view_count: jnum(&item, &["stats", "playCount"]).map(|x| x as u64),
        like_count: jnum(&item, &["stats", "diggCount"]).map(|x| x as u64),
        thumbnail: jstr(v, &["cover"]).or_else(|| jstr(v, &["originCover"])),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn links() {
        assert!(super::matches("https://www.tiktok.com/@leenabhushan/video/6748451240264420610"));
        assert!(super::matches("https://vm.tiktok.com/ZMabc123/"));
        assert!(!super::matches("https://www.tiktok.com/explore"));
    }

    #[test]
    fn other_links() {
        use super::{kind, Kind};
        assert_eq!(kind("https://www.tiktokv.com/share/video/7668090902816017671/"), Some(Kind::Id("7668090902816017671".into())));
        assert_eq!(kind("https://www.tiktok.com/share/video/7668090902816017671/"), Some(Kind::Id("7668090902816017671".into())));
        assert_eq!(kind("https://www.tiktok.com/@/video/7668090902816017671/"), Some(Kind::Id("7668090902816017671".into())));
        assert_eq!(kind("https://www.tiktok.com/t/ZTRC5xgJp"), Some(Kind::Page));
        assert_eq!(kind("https://tiktok.com/@corgibobaa?lang=en"), Some(Kind::User("corgibobaa".into())));
        assert_eq!(kind("tiktokuser:MS4wLjABAAAAM3R2BtjzVT-uAtstkl2iugMzC6AtnpkojJbjiOdDDrdsTiTR75-8lyWJCY5VvDrZ").is_some(), true);
        assert_eq!(
            kind("https://www.tiktok.com/@imanoreotwe/collection/%F0%9F%98%82-7111887189571160875"),
            Some(Kind::Collection { user: "imanoreotwe".into(), name: "%F0%9F%98%82".into(), id: "7111887189571160875".into() })
        );
        assert_eq!(kind("https://www.tiktok.com/@weathernewslive/live"), Some(Kind::Live { user: Some("weathernewslive".into()), room: None }));
        assert_eq!(
            kind("https://m.tiktok.com/share/live/7209423610325322522/?language=en"),
            Some(Kind::Live { user: None, room: Some("7209423610325322522".into()) })
        );
        assert_eq!(kind("https://www.douyin.com/video/6961737553342991651"), Some(Kind::Douyin("6961737553342991651".into())));
        assert_eq!(kind("https://www.tiktok.com/tag/cats"), None);
    }

    #[test]
    fn live_and_app_formats() {
        let info = serde_json::json!({"stream_url": {
            "live_core_sdk_data": {"pull_data": {"stream_data": r#"{"data":{"origin":{"main":{"flv":"https://p/o.flv","hls":"https://p/o.m3u8","sdk_params":"{\"VCodec\":\"h264\",\"vbitrate\":2000000,\"resolution\":\"1920x1080\"}"}}}}"#}},
            "hls_pull_url": "https://p/pull.m3u8", "flv_pull_url": {"FULL_HD1": "https://p/o.flv", "SD1": "https://p/sd.flv"}}});
        let f = super::live_formats(&info);
        let ids: Vec<&str> = f.iter().map(|f| f.format_id.as_str()).collect();
        assert_eq!(ids, ["flv-origin", "hls-origin", "hls-pull", "flv-sd1"]);
        assert_eq!((f[0].height, f[0].tbr), (Some(1080), Some(2000.0)));
        let v = serde_json::json!({"play_addr": {"url_list": ["https://a/1.mp4", "https://www.douyin.com/aweme/v1/play/?x"], "width": 720, "height": 1280},
            "bit_rate": [{"gear_name": "normal_720_0", "bit_rate": 1500000, "is_bytevc1": 1, "play_addr": {"url_list": ["https://a/1.mp4", "https://a/2.mp4"]}}]});
        let f = super::aweme_formats(&v);
        assert_eq!(f.len(), 3);
        assert_eq!((f[1].preference, f[2].vcodec.as_deref(), f[2].tbr), (Some(-1), Some("h265"), Some(1500.0)));
    }
}
