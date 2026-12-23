//! Weverse (`weverse.io`), as yt-dlp's Weverse extractors:
//! - Weverse: a live or its replay (`/<artist>/live/<post id>`);
//! - WeverseMedia: a media post (`/<artist>/media/<post id>`): a replay (as Weverse) or a YouTube video;
//! - WeverseMoment: a moment (`/<artist>/moment/<member>/post/<post id>`);
//! - WeverseLiveTab and WeverseMediaTab: an artist's live and media tabs (`/<artist>/live`, `/<artist>/media[/all|/new]`);
//! - WeverseLive: an artist's page (`/<artist>`): the live now on air.
//!
//! Every API call is signed as the web app signs it: HMAC-SHA1 of the path (with the app's query) and a millisecond
//! counter, under the key the web app ships in the open (`wmsgpad`, `wmd`). Most media need an account: dx reads the
//! session from `--cookies` (`we2_access_token`, `we2_device_id`; never logged) and answers LOGIN_REQUIRED without
//! it, or when it has expired (refresh the browser's cookies). Paid replays without a VOD are DRM_PROTECTED.

use super::common::{b64, cookie, hmac_sha1, now_millis, rx, split_item, uuid4};
use crate::extract::util::{base64_decode, date_from_unix, jpath, jstr};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle};
use serde_json::Value;
use std::collections::BTreeMap;

const SIGNING_KEY: &[u8] = b"1b9cb6378d959b45714bec49971ade22e6e24e42";
const APP_ID: &str = "be4d79eb8fc7bd008ee82c8ec4ff6fd4";
const API_BASE: &str = "https://global.apis.naver.com/weverse/wevweb";
const SITE: &str = "https://weverse.io/";

#[derive(Debug, PartialEq)]
enum Kind {
    Live { artist: String, id: String },
    Media { artist: String, id: String },
    Moment { artist: String, uid: String, id: String },
    LiveTab(String),
    MediaTab(String),
    Channel(String),
}

fn kind(url: &str) -> Option<Kind> {
    let (url, _) = split_item(url);
    let host = r"^https?://(?:www\.|m\.)?weverse\.io/";
    if let Some(c) = rx(&format!(r"{host}([^/?#]+)/live/([\d-]+)")).captures(url) {
        return Some(Kind::Live { artist: c[1].to_string(), id: c[2].to_string() });
    }
    if let Some(c) = rx(&format!(r"{host}([^/?#]+)/media/([\d-]+)")).captures(url) {
        return Some(Kind::Media { artist: c[1].to_string(), id: c[2].to_string() });
    }
    if let Some(c) = rx(&format!(r"{host}([^/?#]+)/moment/([\da-f]+)/post/([\d-]+)")).captures(url) {
        return Some(Kind::Moment { artist: c[1].to_string(), uid: c[2].to_string(), id: c[3].to_string() });
    }
    if let Some(c) = rx(&format!(r"{host}([^/?#]+)/live/?(?:[?#]|$)")).captures(url) {
        return Some(Kind::LiveTab(c[1].to_string()));
    }
    if let Some(c) = rx(&format!(r"{host}([^/?#]+)/media(?:/|/all|/new)?(?:[?#]|$)")).captures(url) {
        return Some(Kind::MediaTab(c[1].to_string()));
    }
    rx(&format!(r"{host}([^/?#]+)/?(?:[?#]|$)")).captures(url).map(|c| Kind::Channel(c[1].to_string()))
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// Python's `quote_plus`: what `update_url_query` writes, so the signed path matches the web app's.
fn quote_plus(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => out.push(b as char),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// `ep` (a path with its own query) with the app's query added, encoded as the web app signs it.
fn api_path(ep: &str) -> String {
    let (path, query) = ep.split_once('?').unwrap_or((ep, ""));
    let mut pairs: Vec<(String, String)> = url::form_urlencoded::parse(query.as_bytes()).into_owned().collect();
    for (k, v) in [("appId", APP_ID), ("language", "en"), ("os", "WEB"), ("platform", "WEB"), ("wpf", "pc")] {
        match pairs.iter_mut().find(|(pk, _)| pk == k) {
            Some(p) => p.1 = v.to_string(),
            None => pairs.push((k.to_string(), v.to_string())),
        }
    }
    let q: Vec<String> = pairs.iter().map(|(k, v)| format!("{}={}", quote_plus(k), quote_plus(v))).collect();
    format!("{path}?{}", q.join("&"))
}

/// The signature query (`wmsgpad`, `wmd`) for `path` at `pad` milliseconds.
fn sign(path: &str, pad: u64) -> String {
    let msg: String = path.chars().take(255).collect();
    let mac = hmac_sha1(SIGNING_KEY, format!("{msg}{pad}").as_bytes());
    format!("wmsgpad={pad}&wmd={}", quote_plus(&b64(&mac)))
}

/// The session from `--cookies`: (access token, device id). An expired token is a login error.
struct Session {
    token: Option<String>,
    device: String,
}

fn jwt_exp(token: &str) -> Option<i64> {
    let payload = token.split('.').nth(1)?;
    let mut p = payload.replace('-', "+").replace('_', "/");
    while p.len() % 4 != 0 {
        p.push('=');
    }
    let v: Value = serde_json::from_slice(&base64_decode(&p)?).ok()?;
    v.get("exp")?.as_i64()
}

fn session(http: &Http) -> Result<Session> {
    let device = cookie(http, SITE, "we2_device_id").unwrap_or_else(uuid4);
    let token = cookie(http, SITE, "we2_access_token");
    if let Some(t) = &token {
        let now = (now_millis() / 1000) as i64;
        if jwt_exp(t).is_some_and(|exp| exp - now < 60) {
            return Err(ExtractError::login(
                "Weverse: the access token in your cookies has expired; open weverse.io in the browser and export fresh cookies",
            ));
        }
    }
    Ok(Session { token, device })
}

fn login_needed() -> ExtractError {
    ExtractError::login("Weverse: this content is only available for logged-in users; pass the browser's weverse.io cookies with --cookies")
}

async fn call(http: &Http, s: &Session, ep: &str, post: bool) -> Result<Value> {
    let path = api_path(ep);
    let url = format!("{API_BASE}{path}&{}", sign(&path, now_millis()));
    let auth = s.token.as_ref().map(|t| format!("Bearer {t}"));
    let mut h: Vec<(&str, &str)> = vec![("Accept", "application/json"), ("Origin", "https://weverse.io"), ("Referer", SITE), ("WEV-device-Id", s.device.as_str())];
    if let Some(a) = &auth {
        h.push(("Authorization", a.as_str()));
    }
    let r = if post {
        h.push(("Content-Type", "application/json"));
        http.post_raw(&url, "{}".into(), &h).await
    } else {
        http.get_json(&url, &h).await
    };
    r.map_err(|e| match e.code {
        "HTTP_FORBIDDEN" if s.token.is_some() => ExtractError::login("Weverse: your account does not have access to this content"),
        "HTTP_FORBIDDEN" => login_needed(),
        _ => e,
    })
}

async fn post_api(http: &Http, s: &Session, id: &str) -> Result<Value> {
    let tail = if s.token.is_some() { "" } else { "/preview" };
    call(http, s, &format!("/post/v1.0/post-{id}{tail}?fieldSet=postV1"), false).await
}

async fn community_id(http: &Http, s: &Session, artist: &str) -> Result<String> {
    let v = call(http, s, &format!("/community/v1.0/communityIdUrlPathByUrlPathArtistCode?keyword={artist}"), false).await?;
    v.get("communityId").map(|c| c.to_string().trim_matches('"').to_string()).ok_or_else(|| ExtractError::unavailable("Weverse: no such artist"))
}

/// yt-dlp's live status: `is_live`, `post_live`, `is_upcoming`, `was_live` or `not_live`.
fn live_status(post: &Value) -> &'static str {
    let v = jpath(post, &["extension", "video"]).cloned().unwrap_or(Value::Null);
    if jstr(&v, &["type"]).as_deref() == Some("LIVE") {
        return match jstr(&v, &["status"]).as_deref() {
            Some("DONE") => "post_live",
            Some("STANDBY" | "DELAY") => "is_upcoming",
            _ => "is_live",
        };
    }
    if v.get("liveToVod").and_then(|b| b.as_bool()) == Some(true) {
        "was_live"
    } else {
        "not_live"
    }
}

fn paid(post: &Value) -> bool {
    let flag = |k: &str| jpath(post, &["extension", "video", k]).or_else(|| post.get(k)).and_then(|b| b.as_bool()) == Some(true);
    flag("paid") || flag("membershipOnly")
}

/// The renditions of a play-info answer: progressive MP4s and HLS masters (their key params on every segment).
fn formats(data: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    for v in jpath(data, &["videos", "list"]).and_then(|a| a.as_array()).into_iter().flatten() {
        let Some(src) = jstr(v, &["source"]).filter(|u| u.starts_with("http")) else { continue };
        let n = |p: &[&str]| jpath(v, p).and_then(|x| x.as_u64());
        let id = jpath(v, &["encodingOption", "id"]).map(|x| x.to_string().trim_matches('"').to_string()).unwrap_or_else(|| format!("http-{}", out.len()));
        let mut f = Format::http(&id, &src, "mp4");
        f.width = n(&["encodingOption", "width"]).map(|x| x as u32);
        f.height = n(&["encodingOption", "height"]).map(|x| x as u32);
        f.vcodec = jstr(v, &["type"]);
        f.tbr = match (n(&["bitrate", "video"]), n(&["bitrate", "audio"])) {
            (Some(a), Some(b)) => Some((a + b) as f64),
            (Some(a), None) => Some(a as f64),
            _ => None,
        };
        f.abr = n(&["bitrate", "audio"]).map(|x| x as f64);
        f.filesize = n(&["size"]);
        out.push(f);
    }
    for st in data.get("streams").and_then(|a| a.as_array()).into_iter().flatten() {
        if jstr(st, &["type"]).as_deref() != Some("HLS") {
            continue;
        }
        let Some(src) = jstr(st, &["source"]).filter(|u| u.starts_with("http")) else { continue };
        let q: Vec<String> = st
            .get("keys")
            .and_then(|k| k.as_array())
            .into_iter()
            .flatten()
            .filter(|k| jstr(k, &["type"]).as_deref() == Some("param"))
            .filter_map(|k| Some(format!("{}={}", quote_plus(&jstr(k, &["name"])?), quote_plus(&jstr(k, &["value"]).unwrap_or_default()))))
            .collect();
        let qs = q.join("&");
        let url = if qs.is_empty() { src } else { format!("{src}{}{qs}", if src.contains('?') { '&' } else { '?' }) };
        let mut f = Format::hls("hls", &url);
        if !qs.is_empty() {
            f.segment_query = Some(qs);
        }
        out.push(f);
    }
    out
}

fn subtitles(play: &Value) -> (BTreeMap<String, Vec<Subtitle>>, BTreeMap<String, Vec<Subtitle>>) {
    let (mut subs, mut auto): (BTreeMap<String, Vec<Subtitle>>, BTreeMap<String, Vec<Subtitle>>) = Default::default();
    for c in jpath(play, &["captions", "list"]).and_then(|a| a.as_array()).into_iter().flatten() {
        let Some(src) = jstr(c, &["source"]) else { continue };
        let ty = jstr(c, &["type"]);
        let tracks = if ty.as_deref() == Some("auto") { &mut auto } else { &mut subs };
        let mut lang = jstr(c, &["locale"])
            .or_else(|| {
                let l = [jstr(c, &["language"]), jstr(c, &["country"])].into_iter().flatten().collect::<Vec<_>>().join("_");
                (!l.is_empty()).then_some(l)
            })
            .unwrap_or_else(|| "und".into());
        if ty.as_deref() == Some("fan") {
            let mut i = 1;
            while tracks.contains_key(&format!("{lang}_fan{i}")) {
                i += 1;
            }
            lang = format!("{lang}_fan{i}");
        }
        let name = [jstr(c, &["label"]), jstr(c, &["fanName"])].into_iter().flatten().collect::<Vec<_>>().join(" - ");
        let name = (!name.is_empty()).then_some(name);
        let (base, query) = src.split_once('?').map(|(a, b)| (a.to_string(), format!("?{b}"))).unwrap_or((src.clone(), String::new()));
        let list = tracks.entry(lang).or_default();
        if let Some(stem) = base.strip_suffix(".ttml").or_else(|| base.strip_suffix(".vtt")) {
            for ext in ["ttml", "vtt"] {
                list.push(Subtitle { url: format!("{stem}.{ext}{query}"), ext: ext.into(), name: name.clone() });
            }
        } else {
            list.push(Subtitle { url: src, ext: "vtt".into(), name });
        }
    }
    (subs, auto)
}

/// The post's details into `m`.
fn post_meta(post: &Value, m: &mut Media) {
    m.title = jstr(post, &["extension", "mediaInfo", "title"]).or_else(|| jstr(post, &["title"])).unwrap_or_else(|| m.id.clone());
    m.description = jstr(post, &["extension", "mediaInfo", "body"]).or_else(|| jstr(post, &["body"]));
    m.uploader = jstr(post, &["author", "profileName"]);
    m.uploader_id = jstr(post, &["author", "memberId"]);
    m.channel_id = jpath(post, &["community", "communityId"])
        .or_else(|| jpath(post, &["author", "communityId"]))
        .map(|v| v.to_string().trim_matches('"').to_string());
    m.duration = jpath(post, &["extension", "video", "playTime"]).and_then(|v| v.as_f64());
    m.timestamp = post.get("publishedAt").and_then(|v| v.as_i64()).map(|ms| ms / 1000);
    m.upload_date = m.timestamp.map(date_from_unix);
    m.thumbnail = jstr(post, &["extension", "mediaInfo", "thumbnail", "url"]).or_else(|| jstr(post, &["extension", "video", "thumb"]));
    m.view_count = jpath(post, &["extension", "video", "playCount"]).and_then(|v| v.as_u64());
    m.like_count = jpath(post, &["extension", "video", "likeCount"]).and_then(|v| v.as_u64());
}

async fn live(http: &Http, s: &Session, artist: &str, id: &str, url: &str) -> Result<Extracted> {
    let post = post_api(http, s, id).await?;
    let vid = jpath(&post, &["extension", "video", "videoId"]).map(|v| v.to_string().trim_matches('"').to_string())
        .ok_or_else(|| ExtractError::unavailable("Weverse: this post has no video"))?;
    let status = live_status(&post);
    let mut m = Media { id: id.to_string(), extractor: "weverse".into(), webpage_url: url.to_string(), channel: Some(artist.to_string()), ..Default::default() };
    post_meta(&post, &mut m);
    let play: Value;
    match status {
        "is_upcoming" => return Err(ExtractError::unavailable("Weverse: the livestream has not yet started")),
        "is_live" => {
            play = call(http, s, &format!("/video/v1.3/lives/{vid}/playInfo?preview.format=json&preview.version=v2"), false).await?;
            let lip: Value = jstr(&play, &["lipPlayback"]).and_then(|j| serde_json::from_str(&j).ok()).unwrap_or(Value::Null);
            let m3u8 = lip.get("media").and_then(|a| a.as_array()).into_iter().flatten()
                .find(|x| jstr(x, &["protocol"]).as_deref() == Some("HLS"))
                .and_then(|x| jstr(x, &["path"]))
                .ok_or_else(|| ExtractError::parse("Weverse: no HLS stream for the live"))?;
            m.formats.push(Format::hls("hls", &m3u8));
            m.is_live = Some(true);
        }
        "post_live" => {
            if paid(&post) {
                return Err(ExtractError::drm("Weverse"));
            }
            return Err(ExtractError::unavailable("Weverse: the livestream has ended and a downloadable VOD is not available"));
        }
        _ => {
            if s.token.is_none() {
                return Err(login_needed());
            }
            let infra = jstr(&post, &["extension", "video", "infraVideoId"]).ok_or_else(|| ExtractError::parse("Weverse: no infra video id"))?;
            let key = call(http, s, &format!("/video/v1.1/vod/{vid}/inKey?preview=false"), true).await?;
            let in_key = jstr(&key, &["inKey"]).ok_or_else(|| ExtractError::parse("Weverse: no VOD key"))?;
            let sid = jstr(&post, &["extension", "video", "serviceId"]).unwrap_or_else(|| "2070".into());
            let prv = if post.get("membershipOnly").and_then(|b| b.as_bool()) == Some(true) { "Y" } else { "N" };
            let u = format!(
                "https://global.apis.naver.com/rmcnmv/rmcnmv/vod/play/v2.0/{infra}?key={}&sid={sid}&pid={}&nonce={}&devt=html5_pc&prv={prv}&aup=N&stpb=N&cpl=en&env=prod&lc=en&adi={}&adu=%2F",
                quote_plus(&in_key),
                uuid4(),
                now_millis(),
                quote_plus(r#"[{"adSystem":"null"}]"#)
            );
            play = http.get_json(&u, &[("Referer", SITE)]).await?;
            m.formats = formats(&play);
            let drm = jstr(&play, &["meta", "provider", "name"]).map(|n| n.to_lowercase()).as_deref() == Some("drm");
            if drm && m.formats.is_empty() {
                return Err(ExtractError::drm("Weverse"));
            }
            if drm {
                tracing::warn!("Weverse: this content is DRM-protected; only a 30-second preview is available");
            }
        }
    }
    let (subs, auto) = subtitles(&play);
    m.subtitles = subs;
    m.automatic_captions = auto;
    if m.formats.is_empty() {
        return Err(ExtractError::unavailable("Weverse: no formats for this video"));
    }
    Ok(Extracted::Video(m))
}

async fn media(http: &Http, s: &Session, artist: &str, id: &str, url: &str) -> Result<Extracted> {
    let post = post_api(http, s, id).await?;
    let ty = jstr(&post, &["extension", "mediaInfo", "mediaType"]).map(|t| t.to_lowercase());
    let yt = jstr(&post, &["extension", "youtube", "youtubeVideoId"]);
    match (ty.as_deref(), yt) {
        (Some("vod"), _) => live(http, s, artist, id, url).await,
        (Some("youtube"), Some(y)) => Ok(Extracted::Url { url: format!("https://www.youtube.com/watch?v={y}") }),
        (Some("image"), _) => Err(ExtractError::unavailable("Weverse: no video content in this post (it is an image)")),
        (Some(t), _) => Err(ExtractError::parse(format!("Weverse: unsupported media type \"{t}\""))),
        (None, _) => Err(ExtractError::unavailable("Weverse: no video content in this post")),
    }
}

async fn moment(http: &Http, s: &Session, artist: &str, uid: &str, id: &str, url: &str) -> Result<Extracted> {
    let post = post_api(http, s, id).await?;
    let vid = jpath(&post, &["extension", "moment", "video", "videoId"]).map(|v| v.to_string().trim_matches('"').to_string())
        .ok_or_else(|| ExtractError::unavailable("Weverse: this moment has no video"))?;
    let info = call(http, s, &format!("/cvideo/v1.0/cvideo-{vid}/playInfo?videoId={vid}"), false).await?;
    let play = info.get("playInfo").cloned().unwrap_or(Value::Null);
    let (subs, auto) = subtitles(&play);
    let ts = post.get("publishedAt").and_then(|v| v.as_i64()).map(|ms| ms / 1000);
    let fs = formats(&play);
    if fs.is_empty() {
        return Err(ExtractError::unavailable("Weverse: no formats for this moment"));
    }
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title: jstr(&post, &["extension", "moment", "body"]).or_else(|| jstr(&post, &["body"])).unwrap_or_else(|| id.to_string()),
        extractor: "weverse:moment".into(),
        webpage_url: url.to_string(),
        channel: Some(artist.to_string()),
        uploader: jstr(&post, &["author", "profileName"]),
        uploader_id: Some(uid.to_string()),
        duration: jpath(&post, &["extension", "moment", "video", "uploadInfo", "playTime"]).and_then(|v| v.as_f64()),
        thumbnail: jstr(&post, &["extension", "moment", "video", "uploadInfo", "imageUrl"]),
        like_count: post.get("emotionCount").and_then(|v| v.as_u64()),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        subtitles: subs,
        automatic_captions: auto,
        formats: fs,
        ..Default::default()
    }))
}

async fn tab(http: &Http, s: &Session, artist: &str, live_tab: bool, url: &str) -> Result<Extracted> {
    let cid = community_id(http, s, artist).await?;
    let (ep, path, extra) = if live_tab {
        (format!("/post/v1.0/community-{cid}/liveTabPosts"), "live", "fieldSet=postsV1")
    } else {
        (format!("/media/v1.0/community-{cid}/more"), "media", "fieldSet=postsV1&filterType=RECENT")
    };
    let mut entries = Vec::new();
    let mut title = None;
    let mut after: Option<String> = None;
    for _ in 0..200 {
        let q = match &after {
            Some(a) => format!("{ep}?{extra}&after={}", quote_plus(a)),
            None => format!("{ep}?{extra}"),
        };
        let page = call(http, s, &q, false).await?;
        for p in page.get("data").and_then(|d| d.as_array()).into_iter().flatten() {
            let Some(pid) = jstr(p, &["postId"]) else { continue };
            title = title.or_else(|| jstr(p, &["community", "communityName"]));
            entries.push(Entry {
                url: format!("https://weverse.io/{artist}/{path}/{pid}"),
                title: jstr(p, &["extension", "mediaInfo", "title"]).or_else(|| jstr(p, &["title"])),
                duration: jpath(p, &["extension", "video", "playTime"]).and_then(|v| v.as_f64()),
                id: Some(pid),
                ..Default::default()
            });
        }
        after = jstr(&page, &["paging", "nextParams", "after"]);
        if after.is_none() {
            break;
        }
    }
    Ok(Extracted::Playlist(Playlist {
        id: format!("{artist}-{path}"),
        title: title.unwrap_or_else(|| format!("{artist} {path}")),
        extractor: if live_tab { "weverse:live-tab" } else { "weverse:media-tab" }.into(),
        webpage_url: url.to_string(),
        entries,
        ..Default::default()
    }))
}

async fn channel(http: &Http, s: &Session, artist: &str) -> Result<Extracted> {
    let cid = community_id(http, s, artist).await?;
    let ep = format!(
        "/post/v1.0/community-{cid}/liveTab?debugMessage=true&fields={}",
        "onAirLivePosts.fieldSet(postsV1).limit(10),reservedLivePosts.fieldSet(postsV1).limit(10)"
    );
    let v = call(http, s, &ep, false).await?;
    let pid = ["onAirLivePosts", "reservedLivePosts"].iter().find_map(|k| {
        v.get(*k)?.get("data")?.as_array()?.iter().find(|p| matches!(live_status(p), "is_live" | "is_upcoming")).and_then(|p| jstr(p, &["postId"]))
    });
    match pid {
        Some(p) => Ok(Extracted::Url { url: format!("https://weverse.io/{artist}/live/{p}") }),
        None => Err(ExtractError::unavailable(format!("Weverse: {artist} is not live now"))),
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let k = kind(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let s = session(http)?;
    match k {
        Kind::Live { artist, id } => live(http, &s, &artist, &id, url).await,
        Kind::Media { artist, id } => media(http, &s, &artist, &id, url).await,
        Kind::Moment { artist, uid, id } => moment(http, &s, &artist, &uid, &id, url).await,
        Kind::LiveTab(a) => tab(http, &s, &a, true, url).await,
        Kind::MediaTab(a) => tab(http, &s, &a, false, url).await,
        Kind::Channel(a) => channel(http, &s, &a).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls() {
        assert_eq!(kind("https://weverse.io/billlie/live/0-107323480"), Some(Kind::Live { artist: "billlie".into(), id: "0-107323480".into() }));
        assert_eq!(kind("https://weverse.io/billlie/media/4-116372884"), Some(Kind::Media { artist: "billlie".into(), id: "4-116372884".into() }));
        assert_eq!(
            kind("https://weverse.io/secretnumber/moment/66a07e164b56a696ee71c99315ffe27b/post/1-117229444"),
            Some(Kind::Moment { artist: "secretnumber".into(), uid: "66a07e164b56a696ee71c99315ffe27b".into(), id: "1-117229444".into() })
        );
        assert_eq!(kind("https://weverse.io/billlie/live/"), Some(Kind::LiveTab("billlie".into())));
        assert_eq!(kind("https://weverse.io/billlie/media/"), Some(Kind::MediaTab("billlie".into())));
        assert_eq!(kind("https://weverse.io/lesserafim/media/all"), Some(Kind::MediaTab("lesserafim".into())));
        assert_eq!(kind("https://weverse.io/lesserafim/media/new"), Some(Kind::MediaTab("lesserafim".into())));
        assert_eq!(kind("https://weverse.io/purplekiss"), Some(Kind::Channel("purplekiss".into())));
        assert_eq!(kind("https://weverse.io/billlie/"), Some(Kind::Channel("billlie".into())));
        assert!(!matches("https://weverse.io/billlie/feed/123"));
    }

    #[test]
    fn signing() {
        let p = api_path("/post/v1.0/post-4-116372884/preview?fieldSet=postV1");
        assert_eq!(p, format!("/post/v1.0/post-4-116372884/preview?fieldSet=postV1&appId={APP_ID}&language=en&os=WEB&platform=WEB&wpf=pc"));
        let q = api_path("/x?fields=a.fieldSet(postsV1).limit(10),b");
        assert!(q.starts_with("/x?fields=a.fieldSet%28postsV1%29.limit%2810%29%2Cb&appId="));
        // HMAC-SHA1 of the first 255 characters and the counter, base64, quoted.
        let s = sign("/a?b=c", 1700000000000);
        let mac = hmac_sha1(SIGNING_KEY, b"/a?b=c1700000000000");
        assert_eq!(s, format!("wmsgpad=1700000000000&wmd={}", quote_plus(&b64(&mac))));
    }

    #[test]
    fn statuses_and_formats() {
        assert_eq!(live_status(&json!({"extension": {"video": {"type": "LIVE", "status": "ONAIR"}}})), "is_live");
        assert_eq!(live_status(&json!({"extension": {"video": {"type": "VOD", "liveToVod": true}}})), "was_live");
        let play = json!({
            "videos": {"list": [{"source": "https://v/1.mp4", "encodingOption": {"id": "720P", "width": 1280, "height": 720}, "bitrate": {"video": 2000, "audio": 128}, "size": 10}]},
            "streams": [{"type": "HLS", "source": "https://v/m.m3u8", "keys": [{"type": "param", "name": "__gda__", "value": "x y"}]}]
        });
        let f = formats(&play);
        assert_eq!((f[0].format_id.as_str(), f[0].height), ("720P", Some(720)));
        assert_eq!(f[1].url, "https://v/m.m3u8?__gda__=x+y");
        assert_eq!(f[1].segment_query.as_deref(), Some("__gda__=x+y"));
        assert!(jwt_exp("a.eyJleHAiOjE3MDAwMDAwMDB9.c") == Some(1700000000));
    }
}
