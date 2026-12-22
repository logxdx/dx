//! Weibo (`weibo.com/<uid>/<post>`, `m.weibo.cn/status/<id>`, `m.weibo.cn/detail/<id>`, `weibo.com/tv/show/<oid>`,
//! `video.weibo.com/show?fid=<oid>`, `weibo.com/u/<uid>`), through the web app's `ajax` API as yt-dlp's Weibo
//! extractors. Weibo sends a first-time visitor to its passport page, which hands out guest cookies; those are fetched
//! the same way the page does and sent along with any of the user's own (`--cookies`).

use crate::extract::util::{date_from_unix, enc, host, jnum, jstr, path_parts, query_param, title_from_text};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use regex::Regex;
use serde_json::{json, Value};
use std::sync::OnceLock;

const ITEM: &str = "#dx-item=";

#[derive(Debug, PartialEq)]
enum Kind {
    /// A post id or its base-62 `mblogid`, and for a post with several videos, which one (1-based).
    Post(String, Option<usize>),
    /// A video object id (`1034:4797699866951785`).
    Video(String),
    User(String),
}

fn kind(url: &str) -> Option<Kind> {
    let h = host(url);
    let p = path_parts(url);
    let alnum = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric());
    static OID: OnceLock<Regex> = OnceLock::new();
    let oid = OID.get_or_init(|| Regex::new(r"^\d+:(?:[\da-f]{32}|\d{16,})$").unwrap());
    let item = url.split_once(ITEM).and_then(|(_, n)| n.parse().ok());
    match (h.as_str(), p.iter().map(String::as_str).collect::<Vec<_>>().as_slice()) {
        ("weibo.cn", ["status" | "detail", id, ..]) if alnum(id) => Some(Kind::Post(id.to_string(), item)),
        ("weibo.com", ["tv", "show", id, ..]) if oid.is_match(id) => Some(Kind::Video(id.to_string())),
        ("video.weibo.com", ["show"]) => query_param(url, "fid").filter(|f| oid.is_match(f)).map(Kind::Video),
        ("weibo.com", ["u", uid, ..]) if uid.bytes().all(|b| b.is_ascii_digit()) => Some(Kind::User(uid.to_string())),
        ("weibo.com", [uid, id, ..]) if uid.bytes().all(|b| b.is_ascii_digit()) && alnum(id) => Some(Kind::Post(id.to_string(), item)),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// The JSON of a JSONP answer (`window.gen_callback && gen_callback({...});`).
fn strip_jsonp(s: &str) -> Option<Value> {
    let a = s.find('(')?;
    let b = s.rfind(')')?;
    serde_json::from_str(s.get(a + 1..b)?).ok()
}

/// Weibo's guest cookies (`SUB`, `SUBP`), as its passport page gets them for a first visit (`genvisitor2`, which
/// answers them in its JSONP body; the older `genvisitor` + `visitor` pair yt-dlp uses as a fallback).
async fn visitor_cookies(http: &Http, referer: &str) -> Result<Vec<String>> {
    let body = http
        .post_form("https://passport.weibo.com/visitor/genvisitor2", &[("cb", "visitor_gray_callback"), ("tid", ""), ("from", "weibo")], &[("Referer", referer)])
        .await?;
    if let Some(d) = strip_jsonp(&body) {
        if let (Some(sub), Some(subp)) = (jstr(&d, &["data", "sub"]), jstr(&d, &["data", "subp"])) {
            return Ok(vec![format!("SUB={sub}"), format!("SUBP={subp}")]);
        }
    }
    let chrome = Regex::new(r"Chrome/(\d+)").ok().and_then(|r| r.captures(&http.user_agent).map(|c| c[1].to_string())).unwrap_or_else(|| "90".into());
    let fp = json!({"browser": format!("Chrome{chrome},0,0,0"), "screenInfo": "1920*1080*24"}).to_string();
    let body = http.post_form("https://passport.weibo.com/visitor/genvisitor", &[("fp", &fp)], &[("Referer", referer)]).await?;
    let d = strip_jsonp(&body).ok_or_else(|| ExtractError::blocked("weibo.com"))?;
    let tid = jstr(&d, &["data", "tid"]).ok_or_else(|| ExtractError::parse("Weibo: no visitor id"))?;
    let conf = jnum(&d, &["data", "confidence"]).unwrap_or(100.0) as u32;
    let u = format!("https://passport.weibo.com/visitor/visitor?t={}&c={conf:03}&_rand=0.{}", enc(&tid), std::process::id());
    let (_, _, cookies) = http.get_with_cookies(&u, &[("Referer", referer)]).await?;
    if !cookies.iter().any(|c| c.starts_with("SUB=")) {
        return Err(ExtractError::blocked("weibo.com"));
    }
    Ok(cookies)
}

struct Api<'a> {
    http: &'a Http,
    cookie: Option<String>,
}

impl<'a> Api<'a> {
    fn new(http: &'a Http) -> Self {
        Api { http, cookie: http.cookie_header("https://weibo.com/") }
    }

    fn headers<'b>(&'b self, referer: &'b str) -> Vec<(&'b str, &'b str)> {
        let mut h = vec![("Referer", referer), ("Accept", "application/json, text/plain, */*")];
        if let Some(c) = &self.cookie {
            h.push(("Cookie", c));
        }
        h
    }

    async fn add_visitor(&mut self, referer: &str) -> Result<()> {
        let got = visitor_cookies(self.http, referer).await?.join("; ");
        self.cookie = Some(match self.cookie.take() {
            Some(c) => format!("{c}; {got}"),
            None => got,
        });
        Ok(())
    }

    /// GET JSON; a detour through the passport page gets guest cookies and tries again.
    async fn get(&mut self, url: &str, referer: &str) -> Result<Value> {
        self.call(url, None, referer).await
    }

    async fn post(&mut self, url: &str, form: &[(&str, &str)], referer: &str) -> Result<Value> {
        self.call(url, Some(form), referer).await
    }

    /// The JSON answer; a detour through the passport page (or `{"ok":-100}`) gets guest cookies and tries again.
    async fn call(&mut self, url: &str, form: Option<&[(&str, &str)]>, referer: &str) -> Result<Value> {
        for attempt in 0..2 {
            let (landed, body) = match form {
                Some(f) => {
                    let (l, b) = self.http.post_form_bytes(url, f, &self.headers(referer)).await?;
                    (l, String::from_utf8_lossy(&b).into_owned())
                }
                None => self.http.get_text(url, &self.headers(referer)).await?,
            };
            let d: Option<Value> = serde_json::from_str(&body).ok();
            let wants_visit = host(&landed) == "passport.weibo.com" || d.as_ref().is_none_or(|d| d["ok"].as_i64() == Some(-100));
            if !wants_visit {
                return Ok(d.unwrap_or(Value::Null));
            }
            if attempt == 0 {
                self.add_visitor("https://passport.weibo.com/visitor/visitor").await?;
                continue;
            }
            return Err(ExtractError::login("Weibo wants a signed-in session for this (pass --cookies)"));
        }
        unreachable!()
    }
}

/// The formats of a post's `media_info`.
fn formats_of(media: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    for p in media["playback_list"].as_array().into_iter().flatten() {
        let pi = &p["play_info"];
        let Some(u) = jstr(pi, &["url"]).filter(|u| u.starts_with("http")) else { continue };
        // The list also holds the seek-preview sprite sheet (`scrubber_*`, an image).
        if jstr(pi, &["mime"]).is_some_and(|m| m.starts_with("image")) || jstr(pi, &["label"]).is_some_and(|l| l.starts_with("scrubber")) {
            continue;
        }
        let ext = jstr(pi, &["mime"]).and_then(|m| crate::extract::util::mime_ext(&m).map(str::to_string)).unwrap_or_else(|| "mp4".into());
        let mut f = Format::http(&jstr(pi, &["label"]).unwrap_or_else(|| format!("v{}", out.len())), &u, &ext);
        f.format_note = jstr(pi, &["quality_desc"]);
        // In bit/s.
        f.tbr = jnum(pi, &["bitrate"]).filter(|b| *b > 0.0).map(|b| b / 1000.0);
        f.vcodec = jstr(pi, &["video_codecs"]);
        f.acodec = jstr(pi, &["audio_codecs"]);
        f.fps = jnum(pi, &["fps"]);
        f.width = jnum(pi, &["width"]).map(|x| x as u32);
        f.height = jnum(pi, &["height"]).map(|x| x as u32);
        f.filesize = jnum(pi, &["size"]).map(|x| x as u64);
        f.asr = jnum(pi, &["audio_sample_rate"]).map(|x| x as u32);
        out.push(f.header("Referer", "https://weibo.com/"));
    }
    if out.is_empty() {
        // Older posts: `stream_url_hd`, `mp4_720p_mp4`, ... links that name their rendition.
        static LABEL: OnceLock<Regex> = OnceLock::new();
        let label = LABEL.get_or_init(|| Regex::new(r"label=(\w+)&template=(\d+)x(\d+)").unwrap());
        let mut seen = std::collections::HashSet::new();
        for (_, v) in media.as_object().into_iter().flatten() {
            let Some(u) = v.as_str().filter(|u| u.starts_with("http") && u.contains("label=")) else { continue };
            if !seen.insert(u.to_string()) {
                continue;
            }
            let c = label.captures(u);
            let mut f = Format::http(c.as_ref().map(|c| c[1].to_string()).as_deref().unwrap_or("mp4"), u, "mp4");
            f.width = c.as_ref().and_then(|c| c[2].parse().ok());
            f.height = c.as_ref().and_then(|c| c[3].parse().ok());
            out.push(f.header("Referer", "https://weibo.com/"));
        }
    }
    out
}

fn media_of(post: &Value, media: &Value, id: String) -> Media {
    let name = ["video_title", "kol_title", "name"].iter().find_map(|k| jstr(media, &[k]).filter(|t| !t.trim().is_empty()));
    let text = jstr(post, &["text_raw"]);
    let title = name
        .map(|t| t.replace('\n', " "))
        .or_else(|| text.as_deref().and_then(|t| title_from_text(t, 72)))
        .unwrap_or_else(|| format!("Weibo video {id}"));
    let ts = jnum(media, &["video_publish_time"]).map(|t| t as i64);
    let uid = jstr(post, &["user", "idstr"]).or_else(|| jstr(post, &["user", "id"]));
    let mblog = jstr(post, &["mblogid"]);
    Media {
        webpage_url: match (&uid, &mblog) {
            (Some(u), Some(m)) => format!("https://weibo.com/{u}/{m}"),
            _ => format!("https://weibo.com/0/{id}"),
        },
        id,
        title,
        extractor: "weibo".into(),
        description: text,
        uploader: jstr(post, &["user", "screen_name"]),
        uploader_id: uid,
        duration: jnum(media, &["duration"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnail: jstr(post, &["page_info", "page_pic"]).filter(|u| u.starts_with("http")),
        view_count: jnum(media, &["online_users_number"]).map(|x| x as u64),
        like_count: jnum(post, &["attitudes_count"]).map(|x| x as u64),
        tags: post["topic_struct"].as_array().into_iter().flatten().filter_map(|t| jstr(t, &["topic_title"])).collect(),
        formats: formats_of(media),
        http_headers: [("Referer".to_string(), "https://weibo.com/".to_string())].into(),
        ..Default::default()
    }
}

fn post_id_of(post: &Value) -> String {
    jstr(post, &["idstr"]).or_else(|| jstr(post, &["id"])).or_else(|| jstr(post, &["mid"])).unwrap_or_default()
}

async fn post(http: &Http, url: &str, id: &str, item: Option<usize>) -> Result<Extracted> {
    let mut api = Api::new(http);
    let d = api.get(&format!("https://weibo.com/ajax/statuses/show?id={}", enc(id)), "https://weibo.com/").await?;
    if d["ok"].as_i64() == Some(0) || d.get("idstr").is_none() && d.get("id").is_none() {
        let msg = jstr(&d, &["message"]).or_else(|| jstr(&d, &["msg"])).unwrap_or_else(|| "post not found".into());
        return Err(ExtractError::unavailable(format!("Weibo: {msg}")));
    }
    let pid = post_id_of(&d);
    let mix: Vec<&Value> = d["mix_media_info"]["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| jstr(m, &["type"]).as_deref() != Some("pic"))
        .collect();
    if mix.is_empty() {
        let m = media_of(&d, &d["page_info"]["media_info"], pid);
        if m.formats.is_empty() {
            return Err(ExtractError::unavailable("this Weibo post has no video"));
        }
        return Ok(Extracted::Video(m));
    }
    let one = |n: usize| {
        let it = mix[n - 1];
        let oid = jstr(it, &["data", "object_id"]).unwrap_or_else(|| format!("{pid}_{n}"));
        media_of(&d, &it["data"]["media_info"], oid)
    };
    if let Some(n) = item {
        if n == 0 || n > mix.len() {
            return Err(ExtractError::unavailable(format!("this Weibo post has no video {n}")));
        }
        return Ok(Extracted::Video(one(n)));
    }
    if mix.len() == 1 {
        return Ok(Extracted::Video(one(1)));
    }
    let base = url.split('#').next().unwrap_or(url);
    Ok(Extracted::Playlist(Playlist {
        id: pid.clone(),
        title: jstr(&d, &["text_raw"]).and_then(|t| title_from_text(&t, 72)).unwrap_or_else(|| format!("Weibo post {pid}")),
        extractor: "weibo".into(),
        webpage_url: base.to_string(),
        uploader: jstr(&d, &["user", "screen_name"]),
        entries: (1..=mix.len())
            .map(|n| {
                let m = one(n);
                Entry { url: format!("{base}{ITEM}{n}"), id: Some(m.id), title: Some(m.title), duration: m.duration, uploader: m.uploader }
            })
            .collect(),
    }))
}

async fn video(http: &Http, oid: &str) -> Result<Extracted> {
    let mut api = Api::new(http);
    let referer = format!("https://weibo.com/tv/show/{oid}");
    let data = format!(r#"{{"Component_Play_Playinfo":{{"oid":"{oid}"}}}}"#);
    let d = api
        .post(&format!("https://weibo.com/tv/api/component?page={}", enc(&format!("/tv/show/{oid}"))), &[("data", &data)], &referer)
        .await?;
    let info = &d["data"]["Component_Play_Playinfo"];
    let mid = jstr(info, &["mid"]).ok_or_else(|| {
        let msg = jstr(&d, &["msg"]).unwrap_or_else(|| "video not found".into());
        ExtractError::unavailable(format!("Weibo: {msg}"))
    })?;
    Ok(Extracted::Url { url: format!("https://weibo.com/0/{mid}") })
}

async fn user(http: &Http, url: &str, uid: &str) -> Result<Extracted> {
    let mut api = Api::new(http);
    let mut entries: Vec<Entry> = Vec::new();
    let mut cursor = "0".to_string();
    let mut uploader = None;
    for _ in 0..100 {
        let d = api
            .get(&format!("https://weibo.com/ajax/profile/getWaterFallContent?uid={uid}&cursor={cursor}"), &format!("https://weibo.com/u/{uid}"))
            .await?;
        let page = &d["data"];
        for v in page["list"].as_array().into_iter().flatten() {
            uploader = uploader.or_else(|| jstr(v, &["user", "screen_name"]));
            let id = jstr(v, &["mblogid"]).unwrap_or_else(|| post_id_of(v));
            if id.is_empty() || entries.iter().any(|e| e.id.as_deref() == Some(id.as_str())) {
                continue;
            }
            let media = &v["page_info"]["media_info"];
            entries.push(Entry {
                url: format!("https://weibo.com/{uid}/{id}"),
                title: ["video_title", "kol_title", "name"].iter().find_map(|k| jstr(media, &[k]).filter(|t| !t.trim().is_empty())),
                duration: jnum(media, &["duration"]),
                uploader: jstr(v, &["user", "screen_name"]),
                id: Some(id),
            });
        }
        let next = page["next_cursor"].as_i64().or_else(|| jstr(page, &["next_cursor"]).and_then(|c| c.parse().ok())).unwrap_or(-1);
        if next < 0 || next.to_string() == cursor {
            break;
        }
        cursor = next.to_string();
    }
    Ok(Extracted::Playlist(Playlist {
        id: uid.to_string(),
        title: uploader.as_ref().map(|u| format!("{u}的视频")).unwrap_or_else(|| uid.to_string()),
        extractor: "weibo:user".into(),
        webpage_url: url.to_string(),
        uploader,
        entries,
    }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Post(id, item) => post(http, url, &id, item).await,
        Kind::Video(oid) => video(http, &oid).await,
        Kind::User(uid) => user(http, url, &uid).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(kind("https://weibo.com/7827771738/N4xlMvjhI"), Some(Kind::Post("N4xlMvjhI".into(), None)));
        assert_eq!(kind("https://m.weibo.cn/status/4189191225395228"), Some(Kind::Post("4189191225395228".into(), None)));
        assert_eq!(kind("https://m.weibo.cn/detail/4189191225395228"), Some(Kind::Post("4189191225395228".into(), None)));
        assert_eq!(kind("https://weibo.com/0/4224132150961381#dx-item=2"), Some(Kind::Post("4224132150961381".into(), Some(2))));
        assert_eq!(kind("https://weibo.com/tv/show/1034:4797699866951785?from=old_pc_videoshow"), Some(Kind::Video("1034:4797699866951785".into())));
        assert_eq!(kind("https://weibo.com/tv/show/1034:633c288cc043d0ca7808030f1157da64"), Some(Kind::Video("1034:633c288cc043d0ca7808030f1157da64".into())));
        assert_eq!(kind("https://video.weibo.com/show?fid=1034:4967272104787984"), Some(Kind::Video("1034:4967272104787984".into())));
        assert_eq!(kind("https://weibo.com/u/2066652961?tabtype=video"), Some(Kind::User("2066652961".into())));
        assert_eq!(kind("https://weibo.com/hot/weibo"), None);
        assert_eq!(kind("https://weibo.com/u"), None);
    }

    #[test]
    fn jsonp_and_formats() {
        let d = strip_jsonp(r#"window.gen_callback && gen_callback({"retcode":20000000,"data":{"tid":"a+b","confidence":95}});"#).unwrap();
        assert_eq!(jstr(&d, &["data", "tid"]).as_deref(), Some("a+b"));
        let media = json!({"playback_list": [{"play_info": {"url": "https://f.video.weibocdn.com/a.mp4?label=mp4_720p", "label": "mp4_720p",
            "quality_desc": "高清 720P", "mime": "video/mp4", "width": 1280, "height": 720, "bitrate": 0}}]});
        let f = formats_of(&media);
        assert_eq!((f[0].format_id.as_str(), f[0].height, f[0].tbr), ("mp4_720p", Some(720), None));
        let sprite = json!({"playback_list": [{"play_info": {"url": "https://wx1.sinaimg.cn/large/a.jpg", "label": "scrubber_hd", "mime": "image/jpeg"}}]});
        assert!(formats_of(&sprite).is_empty());
        let old = json!({"stream_url": "https://f/a.mp4?label=mp4_ld&template=640x360.25.0", "h5_url": "https://f/a.mp4?label=mp4_ld&template=640x360.25.0"});
        let f = formats_of(&old);
        assert_eq!((f.len(), f[0].height), (1, Some(360)));
    }
}
