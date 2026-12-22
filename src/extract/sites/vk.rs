//! VK videos and clips (`vk.com/video-1_2`, `vkvideo.ru/video-1_2`, `vk.com/clip-1_2`, `?z=video-1_2` links,
//! `video_ext.php?oid=&id=` embeds), read from the `al_video.php` answer the site's own player loads: progressive MP4
//! per height, the HLS and DASH manifests, subtitles. A video VK only links to another host (YouTube, Rutube, ...)
//! is handed to that host's extractor. Also, as yt-dlp's VK extractors: a user's or community's videos and video
//! playlists (`vk.com/video/@name`, `vkvideo.ru/playlist/-1_2`), the videos of a wall post (`vk.com/wall-1_2`), and
//! VK Play Live streams and recordings (`live.vkvideo.ru/<user>[/record/<id>]`, `vkplay.live/...`).

use crate::extract::util::{date_from_unix, host, html_unescape, jnum, jstr, path_parts, query_param};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

fn vk_host(url: &str) -> bool {
    let h = host(url);
    matches!(h.as_str(), "vk.com" | "new.vk.com" | "vk.ru" | "vkvideo.ru") || h.ends_with(".vkvideo.ru")
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some() || other(url).is_some()
}

#[derive(Debug, PartialEq)]
enum Other {
    /// A user's or community's videos (`vk.com/video/@name`, `vkvideo.ru/@name`), with the section asked for.
    UserVideos(String),
    /// A video playlist (`vk.com/video/playlist/-1_2`, `vkvideo.ru/playlist/-1_2`).
    Playlist(String, String),
    WallPost(String),
    /// VK Play Live: a stream recording (user, record id) or a channel's live stream.
    PlayRecord(String, String),
    PlayLive(String),
}

fn other(url: &str) -> Option<Other> {
    let h = host(url);
    let p = path_parts(url);
    let p: Vec<&str> = p.iter().map(String::as_str).collect();
    static PL: OnceLock<Regex> = OnceLock::new();
    let pl = PL.get_or_init(|| Regex::new(r"^(-?\d+)_(-?\d+)$").unwrap());
    static WALL: OnceLock<Regex> = OnceLock::new();
    let wall = WALL.get_or_init(|| Regex::new(r"^wall(-?\d+_\d+)$").unwrap());
    if matches!(h.as_str(), "vkplay.live" | "live.vkplay.ru" | "live.vkvideo.ru") {
        return match p.as_slice() {
            [user, "record", id, ..] if id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') => Some(Other::PlayRecord(user.to_string(), id.to_string())),
            [user] if !user.is_empty() => Some(Other::PlayLive(user.to_string())),
            _ => None,
        };
    }
    if matches!(h.as_str(), "vk.com" | "new.vk.com") {
        // `vk.com/wall-1_2`, `vk.com/<page>?w=wall-1_2`
        if let Some(c) = p.first().and_then(|s| wall.captures(s)) {
            return Some(Other::WallPost(c[1].to_string()));
        }
        if let Some(c) = query_param(url, "w").and_then(|w| wall.captures(&w).map(|c| c[1].to_string())) {
            return Some(Other::WallPost(c));
        }
    }
    let rest: &[&str] = match (h.as_str(), p.as_slice()) {
        ("vk.com" | "new.vk.com", ["video", rest @ ..]) => rest,
        ("vkvideo.ru", rest) => rest,
        _ => return None,
    };
    if query_param(url, "z").is_some_and(|z| z.starts_with("video")) {
        return None;
    }
    match rest {
        ["playlist", id] => pl.captures(id).map(|c| Other::Playlist(c[1].to_string(), c[2].to_string())),
        [name] | [name, "all"] if name.len() > 1 && name.starts_with('@') => Some(Other::UserVideos(name.to_string())),
        _ => None,
    }
}

/// An `al_*.php` answer's payload list (after the status code), as the site's own pages load them.
async fn al_payload(http: &Http, path: &str, form: &[(&str, &str)]) -> Result<Vec<Value>> {
    let endpoint = format!("https://vk.com/{path}.php");
    let mut form = form.to_vec();
    form.push(("al", "1"));
    let (final_url, body) = http.post_form_bytes(&endpoint, &form, &[("Referer", &endpoint), ("X-Requested-With", "XMLHttpRequest")]).await?;
    if url::Url::parse(&final_url).is_ok_and(|u| u.path() == "/challenge.html") {
        return Err(ExtractError::blocked("vk.com"));
    }
    let d: Value = serde_json::from_str(&decode_cp1251(&body)).map_err(|e| ExtractError::parse(format!("VK: not JSON ({e})")))?;
    let payload = d["payload"].as_array().ok_or_else(|| ExtractError::parse("VK: no payload"))?;
    let code = payload.first().map(|c| c.as_str().map(str::to_string).unwrap_or_else(|| c.to_string())).unwrap_or_default();
    let items = payload.get(1).and_then(Value::as_array).cloned().unwrap_or_default();
    match code.as_str() {
        "3" | "4" => Err(ExtractError::login("VK: this needs a signed-in session (--cookies)")),
        "8" => {
            let msg = items.first().and_then(Value::as_str).map(clean).unwrap_or_default();
            Err(ExtractError::unavailable(format!("VK: {}", msg.trim_matches('"'))))
        }
        _ => Ok(items),
    }
}

async fn video_list(http: &Http, url: &str, page_id: &str, section: &str, title: Option<String>) -> Result<Extracted> {
    let mut entries: Vec<Entry> = Vec::new();
    let mut offset = 0u64;
    for _ in 0..1000 {
        let off = offset.to_string();
        let mut form = vec![("oid", page_id), ("section", section)];
        if offset > 0 {
            form.push(("offset", &off));
        }
        let items = al_payload(http, "al_video", &form).await?;
        let l = &items.first().cloned().unwrap_or(Value::Null)[section];
        if offset == 0 && !l.is_object() {
            return Err(ExtractError::login("VK shows this video list only to signed-in viewers (pass --cookies with a vk.com session)"));
        }
        let count = jnum(l, &["count"]).unwrap_or(0.0) as u64;
        let total = jnum(l, &["total"]).unwrap_or(0.0) as u64;
        for v in l["list"].as_array().into_iter().flatten() {
            let (Some(o), Some(i)) = (v.get(0).and_then(Value::as_i64), v.get(1).and_then(Value::as_i64)) else { continue };
            let id = format!("{o}_{i}");
            if entries.iter().any(|e| e.id.as_deref() == Some(id.as_str())) {
                continue;
            }
            entries.push(Entry {
                url: format!("https://vk.com/video{id}"),
                title: v.get(3).and_then(Value::as_str).map(|t| html_unescape(t)),
                id: Some(id),
                ..Default::default()
            });
        }
        // `count` is how many this answer holds.
        offset += count;
        if count == 0 || offset >= total {
            break;
        }
    }
    Ok(Extracted::Playlist(Playlist {
        id: format!("{page_id}_{section}"),
        title: title.unwrap_or_else(|| format!("{page_id}_{section}")),
        extractor: "vk:uservideos".into(),
        webpage_url: url.to_string(),
        uploader: None,
        entries,
    }))
}

fn panel_title(html: &str) -> Option<String> {
    let re = Regex::new(r#"(?s)<[^>]+class="[^"]*\bVideoInfoPanel__title\b[^"]*"[^>]*>(.*?)</"#).ok()?;
    re.captures(html).map(|c| clean(&c[1])).filter(|t| !t.is_empty())
}

async fn user_videos(http: &Http, url: &str, name: &str) -> Result<Extracted> {
    let login = || ExtractError::login("VK shows video lists only to signed-in viewers (pass --cookies with a vk.com / vkvideo.ru session)");
    let (landed, html) = match http.get_text(url, &[]).await {
        Ok(x) => x,
        Err(e) if e.code == "NETWORK" && e.message.contains("redirect") => return Err(login()),
        Err(e) => return Err(e),
    };
    if landed.contains("errorCode=") || landed.contains("login.vk") {
        return Err(login());
    }
    if url::Url::parse(&landed).is_ok_and(|u| u.path() == "/challenge.html") {
        return Err(ExtractError::blocked("vk.com"));
    }
    let cur = crate::extract::util::json_after(&html, "var newCur =").or_else(|| crate::extract::util::json_after(&html, "var newCur="));
    let oid = cur
        .as_ref()
        .and_then(|c| c["oid"].as_i64())
        .map(|o| o.to_string())
        .ok_or_else(|| ExtractError::new("NOT_FOUND", format!("VK: no videos page for {name}")))?;
    let section = query_param(url, "section").unwrap_or_else(|| "all".into());
    video_list(http, url, &oid, &section, panel_title(&html).or_else(|| Some(name.to_string()))).await
}

async fn wall_post(http: &Http, id: &str) -> Result<Extracted> {
    let w = format!("wall{id}");
    let items = al_payload(http, "wkview", &[("act", "show"), ("w", &w)]).await?;
    let html = items.get(1).and_then(Value::as_str).unwrap_or("");
    static AUTHOR: OnceLock<Regex> = OnceLock::new();
    let author = AUTHOR
        .get_or_init(|| Regex::new(r#"(?s)class="[^"]*\bPostHeaderTitle__authorName\b[^"]*"[^>]*>(.*?)</"#).unwrap())
        .captures(html)
        .map(|c| clean(&c[1]))
        .filter(|a| !a.is_empty());
    let body = html.find("id=\"wl_post_body\"").map(|i| &html[i..]).unwrap_or(html);
    static VIDEO: OnceLock<Regex> = OnceLock::new();
    let video = VIDEO.get_or_init(|| Regex::new(r#"<a[^>]+href=["'](/video-?\d+_\d+)[^"']*"#).unwrap());
    let mut entries: Vec<Entry> = Vec::new();
    for c in video.captures_iter(body) {
        let u = format!("https://vk.com{}", &c[1]);
        let vid = c[1].trim_start_matches("/video").to_string();
        if !entries.iter().any(|e| e.url == u) {
            entries.push(Entry { url: u, id: Some(vid), ..Default::default() });
        }
    }
    if entries.is_empty() {
        return Err(ExtractError::unavailable("VK: this post has no videos (audio attachments are not supported)"));
    }
    Ok(Extracted::Playlist(Playlist {
        id: id.to_string(),
        title: match &author {
            Some(a) => format!("{a} - Wall post {id}"),
            None => format!("Wall post {id}"),
        },
        extractor: "vk:wallpost".into(),
        webpage_url: format!("https://vk.com/wall{id}"),
        uploader: author,
        entries,
    }))
}

/// The formats of a VK Play stream or recording (`data[0].playerUrls`).
fn play_formats(info: &Value) -> Vec<Format> {
    const RES: [(&str, u32, u32); 7] =
        [("tiny", 256, 144), ("lowest", 426, 240), ("low", 640, 360), ("medium", 852, 480), ("high", 1280, 720), ("full_hd", 1920, 1080), ("quad_hd", 2560, 1440)];
    let mut out = Vec::new();
    for s in info.pointer("/data/0/playerUrls").and_then(Value::as_array).into_iter().flatten() {
        let (Some(u), Some(t)) = (jstr(s, &["url"]).filter(|u| u.starts_with("http")), jstr(s, &["type"]).filter(|t| !t.is_empty())) else { continue };
        if t.contains("hls") || u.contains(".m3u8") {
            out.push(Format::hls(&t, &u));
        } else if matches!(t.as_str(), "live_dash" | "live_playback_dash") {
            continue;
        } else if t.contains("dash") || t == "dash_sep" {
            // `dash`, `ondemand_dash`: manifests.
            out.push(Format::dash(&t, &u));
        } else {
            let mut f = Format::http(&t, &u, "mp4");
            if let Some((_, w, h)) = RES.iter().find(|(k, _, _)| *k == t) {
                f.width = Some(*w);
                f.height = Some(*h);
            }
            out.push(f);
        }
    }
    out
}

fn play_media(info: &Value, id: String, url: &str, formats: Vec<Format>) -> Media {
    let owner = if info["user"].is_object() { &info["user"] } else { &info["blog"]["owner"] };
    let ts = jnum(info, &["startTime"]).map(|t| t as i64);
    Media {
        title: jstr(info, &["title"]).unwrap_or_else(|| id.clone()),
        id,
        extractor: "vkplay".into(),
        webpage_url: url.to_string(),
        uploader: jstr(owner, &["nick"]),
        uploader_id: jstr(owner, &["id"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jnum(info, &["duration"]),
        view_count: jnum(info, &["count", "views"]).map(|x| x as u64),
        like_count: jnum(info, &["count", "likes"]).map(|x| x as u64),
        thumbnail: jstr(info, &["previewUrl"]),
        is_live: info["isOnline"].as_bool(),
        tags: jstr(info, &["category", "title"]).into_iter().collect(),
        formats,
        ..Default::default()
    }
}

/// The page's `initial-state` data, at `path`.
async fn play_initial_state(http: &Http, url: &str, path: &[&str]) -> Result<Value> {
    let (_, html) = http.get_text(url, &[]).await?;
    let state = crate::extract::util::json_after_re(&html, &Regex::new(r#"<script[^>]+\bid="initial-state"[^>]*>"#).unwrap()).unwrap_or(Value::Null);
    crate::extract::util::jpath(&state, path).filter(|v| v.is_object()).cloned().ok_or_else(|| ExtractError::parse("VK Play page without stream data"))
}

async fn play_record(http: &Http, url: &str, user: &str, id: &str) -> Result<Extracted> {
    let api = format!("https://api.vkplay.live/v1/blog/{user}/public_video_stream/record/{id}");
    let rec = match http.get_json(&api, &[]).await {
        Ok(d) if d["data"]["record"].is_object() => d["data"]["record"].clone(),
        _ => play_initial_state(http, url, &["record", "currentRecord", "data"]).await?,
    };
    let formats = play_formats(&rec);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("VK Play: this recording has no playable stream"));
    }
    let mut m = play_media(&rec, id.to_string(), url, formats);
    m.is_live = Some(false);
    Ok(Extracted::Video(m))
}

async fn play_live(http: &Http, url: &str, user: &str) -> Result<Extracted> {
    let api = format!("https://api.vkplay.live/v1/blog/{user}/public_video_stream");
    let info = match http.get_json(&api, &[]).await {
        Ok(d) if d.is_object() && d.get("error").is_none() => d,
        _ => play_initial_state(http, url, &["stream", "stream", "data", "stream"]).await?,
    };
    let formats = play_formats(&info);
    if formats.is_empty() {
        return Err(ExtractError::new("NOT_LIVE", format!("VK Play: {user} is not live now")));
    }
    let id = jstr(&info, &["id"]).unwrap_or_else(|| user.to_string());
    Ok(Extracted::Video(play_media(&info, id, url, formats)))
}

async fn extract_other(http: &Http, url: &str, o: Other) -> Result<Extracted> {
    match o {
        Other::UserVideos(name) => user_videos(http, url, &name).await,
        Other::Playlist(owner, n) => {
            let title = match http.get_text(url, &[]).await {
                Ok((_, html)) => panel_title(&html),
                Err(_) => None,
            };
            video_list(http, url, &owner, &format!("playlist_{n}"), title).await
        }
        Other::WallPost(id) => wall_post(http, &id).await,
        Other::PlayRecord(user, id) => play_record(http, url, &user, &id).await,
        Other::PlayLive(user) => play_live(http, url, &user).await,
    }
}

/// `<owner>_<id>` (owner negative for a community).
fn video_id(url: &str) -> Option<String> {
    if !vk_host(url) {
        return None;
    }
    let u = url::Url::parse(url).ok()?;
    if u.path().trim_end_matches('/') == "/video_ext.php" {
        let (oid, id) = (query_param(url, "oid")?, query_param(url, "id")?);
        let ok = oid.trim_start_matches('-').chars().all(|c| c.is_ascii_digit()) && id.chars().all(|c| c.is_ascii_digit());
        return (ok && !id.is_empty() && oid != "-" && !oid.is_empty()).then(|| format!("{oid}_{id}"));
    }
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^(?:video|clip)(-?\d+_\d+)$").unwrap());
    let first = u.path().trim_matches('/');
    if let Some(c) = re.captures(first) {
        return Some(c[1].to_string());
    }
    // `vk.com/videos-77521?z=video-77521_162222515%2Fclub77521`, `vk.com/feed?z=video...`
    let z = query_param(url, "z")?;
    let z = z.split('/').next().unwrap_or("");
    re.captures(z).map(|c| c[1].to_string())
}

/// Windows-1251, which `al_video.php` answers in.
fn decode_cp1251(b: &[u8]) -> String {
    const HIGH: [char; 64] = [
        'Ђ', 'Ѓ', '‚', 'ѓ', '„', '…', '†', '‡', '€', '‰', 'Љ', '‹', 'Њ', 'Ќ', 'Ћ', 'Џ', 'ђ', '‘', '’', '“', '”', '•', '–', '—',
        '\u{fffd}', '™', 'љ', '›', 'њ', 'ќ', 'ћ', 'џ', '\u{a0}', 'Ў', 'ў', 'Ј', '¤', 'Ґ', '¦', '§', 'Ё', '©', 'Є', '«', '¬',
        '\u{ad}', '®', 'Ї', '°', '±', 'І', 'і', 'ґ', 'µ', '¶', '·', 'ё', '№', 'є', '»', 'ј', 'Ѕ', 'ѕ', 'ї',
    ];
    b.iter()
        .map(|&c| match c {
            0..=0x7f => c as char,
            0x80..=0xbf => HIGH[(c - 0x80) as usize],
            _ => char::from_u32(0x410 + (c - 0xc0) as u32).unwrap_or('\u{fffd}'),
        })
        .collect()
}

fn height_of(key: &str) -> Option<u32> {
    let digits: String = key.trim_start_matches("url").trim_start_matches("cache").chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// The formats in the player's parameters (`url720`, `hls`, `dash_sep`, ...).
fn formats_from(params: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    let Some(m) = params.as_object() else { return out };
    for (k, v) in m {
        let Some(u) = v.as_str().filter(|u| u.starts_with("http") || u.starts_with("//")) else { continue };
        let u = crate::extract::util::abs_url(u);
        if k.starts_with("url") || k.starts_with("cache") || matches!(k.as_str(), "extra_data" | "live_mp4" | "postlive_mp4") {
            if k.starts_with("url") || k.starts_with("cache") {
                if height_of(k).is_none() {
                    continue;
                }
            }
            let mut f = Format::http(k, &u, "mp4");
            f.height = height_of(k);
            out.push(f);
        } else if k.starts_with("hls") && k != "hls_live_playback" {
            out.push(Format::hls(k, &u));
        } else if k.starts_with("dash") && !matches!(k.as_str(), "dash_live_playback" | "dash_uni") {
            out.push(Format::dash(k, &u));
        }
    }
    out
}

fn subtitles_from(params: &Value) -> BTreeMap<String, Vec<Subtitle>> {
    let mut subs: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for s in params["subs"].as_array().into_iter().flatten() {
        let Some(u) = jstr(s, &["url"]) else { continue };
        let ext = jstr(s, &["title"]).and_then(|t| t.rsplit('.').next().map(str::to_string)).filter(|e| e.len() <= 4).unwrap_or_else(|| "vtt".into());
        subs.entry(jstr(s, &["lang"]).unwrap_or_else(|| "en".into())).or_default().push(Subtitle { url: u, ext, name: None });
    }
    subs
}

/// Plain text of a bit of VK's HTML (an error message).
fn clean(s: &str) -> String {
    static TAG: OnceLock<Regex> = OnceLock::new();
    let t = TAG.get_or_init(|| Regex::new(r"(?s)<[^>]*>").unwrap()).replace_all(s, " ");
    html_unescape(t.split_whitespace().collect::<Vec<_>>().join(" ").as_str())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if video_id(url).is_none() {
        if let Some(o) = other(url) {
            return extract_other(http, url, o).await;
        }
    }
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let mut form = vec![("act", "show".to_string()), ("video", id.clone()), ("al", "1".to_string())];
    // Some videos only play with the playlist they were linked from.
    if let Some(list) = query_param(url, "list").filter(|l| l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')) {
        form.push(("list", list));
    }
    let form: Vec<(&str, &str)> = form.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let endpoint = "https://vk.com/al_video.php";
    let (final_url, body) = http
        .post_form_bytes(endpoint, &form, &[("Referer", endpoint), ("X-Requested-With", "XMLHttpRequest")])
        .await?;
    if url::Url::parse(&final_url).is_ok_and(|u| u.path() == "/challenge.html") {
        return Err(ExtractError::blocked("vk.com"));
    }
    let text = decode_cp1251(&body);
    let d: Value = serde_json::from_str(&text).map_err(|e| ExtractError::parse(format!("VK: not JSON ({e})")))?;
    let payload = d["payload"].as_array().ok_or_else(|| ExtractError::parse("VK: no payload"))?;
    let code = payload.first().map(|c| c.as_str().map(str::to_string).unwrap_or_else(|| c.to_string())).unwrap_or_default();
    let items = payload.get(1).and_then(Value::as_array).cloned().unwrap_or_default();
    match code.as_str() {
        "3" => return Err(ExtractError::login("VK: this video needs a signed-in session (--cookies)")),
        "8" => {
            let msg = items.first().and_then(Value::as_str).map(clean).unwrap_or_default();
            return Err(ExtractError::unavailable(format!("VK: {}", msg.trim_matches('"'))));
        }
        _ => {}
    }
    let info_page = items.get(1).and_then(Value::as_str).unwrap_or("");
    let opts = items.last().cloned().unwrap_or(Value::Null);
    let mv = &opts["mvData"];
    let params = opts.pointer("/player/params/0").cloned().unwrap_or(Value::Null);
    let formats = formats_from(&params);
    if formats.is_empty() {
        // A video VK hosts elsewhere: the page has that host's player.
        let page = format!("https://vk.com/video{id}");
        if let Some(embed) = super::generic::find_embeds(&page, info_page).into_iter().next() {
            return Ok(Extracted::Url { url: embed });
        }
        let msg = clean(info_page);
        return Err(if msg.is_empty() {
            ExtractError::unavailable("VK returned no streams (private, removed or needs --cookies)")
        } else {
            ExtractError::unavailable(format!("VK: {}", msg.chars().take(200).collect::<String>()))
        });
    }
    let ts = jnum(&params, &["date"]).map(|t| t as i64).filter(|t| *t > 0);
    let title = jstr(mv, &["title"]).or_else(|| jstr(&params, &["md_title"])).map(|t| html_unescape(&t)).unwrap_or_else(|| id.clone());
    let description = jstr(mv, &["desc"]).map(|d| clean(&d.replace("<br>", "\n"))).filter(|d| !d.is_empty());
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title,
        extractor: "vk".into(),
        webpage_url: format!("https://vkvideo.ru/video{id}"),
        description,
        uploader: jstr(&params, &["md_author"]).map(|a| html_unescape(&a)),
        uploader_id: jstr(&params, &["author_id"]).or_else(|| jstr(mv, &["authorId"])),
        duration: jnum(mv, &["duration"]).or_else(|| jnum(&params, &["duration"])),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        like_count: jnum(mv, &["likes"]).map(|x| x as u64),
        thumbnail: jstr(&params, &["jpg"]),
        is_live: Some(jnum(&params, &["live"]) == Some(2.0)),
        subtitles: subtitles_from(&params),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids() {
        assert_eq!(video_id("https://vk.com/video205387401_165548505").as_deref(), Some("205387401_165548505"));
        assert_eq!(video_id("https://vkvideo.ru/video-18403220_456239696").as_deref(), Some("-18403220_456239696"));
        assert_eq!(video_id("https://vk.com/clip30014565_456240946").as_deref(), Some("30014565_456240946"));
        assert_eq!(video_id("https://vk.com/videos-77521?z=video-77521_162222515%2Fclub77521").as_deref(), Some("-77521_162222515"));
        assert_eq!(video_id("https://vk.com/video_ext.php?oid=-77521&id=162222515&hash=87b046504ccd8bfa").as_deref(), Some("-77521_162222515"));
        assert_eq!(video_id("https://m.vk.com/video-93049196_456239755?list=ln-cBjJ7S4jYYx3ADnmDT").as_deref(), Some("-93049196_456239755"));
        assert_eq!(video_id("https://vksport.vkvideo.ru/video-124096712_456240773").as_deref(), Some("-124096712_456240773"));
        assert_eq!(video_id("https://vk.com/video/@mobidevices"), None);
        assert_eq!(video_id("https://vk.com/wall-23538238_35"), None);
        assert_eq!(video_id("https://example.com/video1_2"), None);
    }

    #[test]
    fn other_links() {
        assert_eq!(other("https://vk.com/video/@mobidevices"), Some(Other::UserVideos("@mobidevices".into())));
        assert_eq!(other("https://vk.com/video/@mobidevices?section=uploaded"), Some(Other::UserVideos("@mobidevices".into())));
        assert_eq!(other("https://vk.com/video/@gorkyfilmstudio/all"), Some(Other::UserVideos("@gorkyfilmstudio".into())));
        assert_eq!(other("https://vkvideo.ru/@mobidevices"), Some(Other::UserVideos("@mobidevices".into())));
        assert_eq!(other("https://vkvideo.ru/playlist/-204353299_426"), Some(Other::Playlist("-204353299".into(), "426".into())));
        assert_eq!(other("https://vk.com/video/playlist/-174476437_2"), Some(Other::Playlist("-174476437".into(), "2".into())));
        assert_eq!(other("https://vkvideo.ru/playlist/-51890028_-2"), Some(Other::Playlist("-51890028".into(), "-2".into())));
        assert_eq!(other("https://vk.com/bs.official?w=wall-23538238_35"), Some(Other::WallPost("-23538238_35".into())));
        assert_eq!(other("https://vk.com/wall-32370614_7173954"), Some(Other::WallPost("-32370614_7173954".into())));
        assert_eq!(other("https://m.vk.com/wall-23538238_35"), Some(Other::WallPost("-23538238_35".into())));
        assert_eq!(
            other("https://live.vkvideo.ru/lebwa/record/33a4e4ce-e3ef-49db-bb14-f006cc6fabc9/records"),
            Some(Other::PlayRecord("lebwa".into(), "33a4e4ce-e3ef-49db-bb14-f006cc6fabc9".into()))
        );
        assert_eq!(other("https://vkplay.live/bayda"), Some(Other::PlayLive("bayda".into())));
        assert_eq!(other("https://live.vkplay.ru/lebwa"), Some(Other::PlayLive("lebwa".into())));
        assert_eq!(other("https://vk.com/video/@mobidevices?z=video-1_2"), None);
        assert_eq!(other("https://vk.com/durov"), None);
        let info = serde_json::json!({"data": [{"playerUrls": [{"type": "high", "url": "https://v/h.mp4"}, {"type": "hls", "url": "https://v/m.m3u8"}, {"type": "live_dash", "url": "https://v/d.mpd"}, {"type": "low", "url": ""}]}]});
        let f = play_formats(&info);
        assert_eq!((f.len(), f[0].height, f[1].format_id.as_str()), (2, Some(720), "hls"));
    }

    #[test]
    fn cp1251_and_params() {
        assert_eq!(decode_cp1251(&[0xcf, 0xf0, 0xe8, 0xe2, 0xe5, 0xf2, b'!', 0xa8]), "Привет!Ё");
        let p = serde_json::json!({"url240": "https://a/240", "url720": "https://a/720", "hls": "https://a/m.m3u8",
            "hls_live_playback": "https://a/l.m3u8", "dash_sep": "https://a/d.mpd", "dash_uni": "https://a/u.mpd", "jpg": "https://a/t.jpg",
            "subs": [{"lang": "ru", "url": "https://a/s.vtt", "title": "ru.vtt"}]});
        let mut ids: Vec<String> = formats_from(&p).into_iter().map(|f| format!("{}:{:?}", f.format_id, f.height)).collect();
        ids.sort();
        assert_eq!(ids, vec!["dash_sep:None", "hls:None", "url240:Some(240)", "url720:Some(720)"]);
        assert_eq!(subtitles_from(&p)["ru"][0].ext, "vtt");
    }
}
