//! Rutube videos (`rutube.ru/video/<id>`, `/video/private/<id>?p=...`, `/play/embed/<id>`, `/live/video/<id>`): the
//! video API gives the details, the play-options API the HLS ladder and subtitles. Lists: tags (`/tags/video/<n>`),
//! a person's videos (`/video/person/<n>`), playlists (`/plst/<n>`), channels (`/channel/<n>[/videos|/shorts]`, `/u/<slug>`).

use crate::extract::util::{date_from_unix, host, jnum, jstr, path_parts, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;

pub fn matches(url: &str) -> bool {
    video_id(url).is_some() || list_kind(url).is_some()
}

/// The 32-hex-digit id, or the numeric id of an old embed link (`/play/embed/6722881`).
fn video_id(url: &str) -> Option<String> {
    if host(url) != "rutube.ru" {
        return None;
    }
    let p = path_parts(url);
    let rest: Vec<&str> = p.iter().map(String::as_str).collect();
    let id = match rest.as_slice() {
        ["video", "private", id, ..] | ["live", "video", "private", id, ..] => *id,
        ["video", "embed", id, ..] | ["play", "embed", id, ..] | ["embed", id, ..] => *id,
        ["video", id, ..] | ["live", "video", id, ..] => *id,
        _ => return None,
    };
    let hex32 = id.len() == 32 && id.chars().all(|c| c.is_ascii_digit() || matches!(c, 'a'..='f'));
    let numeric_embed = id.chars().all(|c| c.is_ascii_digit()) && !id.is_empty() && rest.contains(&"embed");
    (hex32 || numeric_embed).then(|| id.to_string())
}

/// The `p=` key of a private link, passed on to both APIs.
fn private_key(url: &str) -> Option<String> {
    crate::extract::util::query_param(url, "p").filter(|p| !p.is_empty())
}

fn formats_from(options: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    if let Some(m) = options["video_balancer"].as_object() {
        // `default` and `m3u8` are usually the same playlist.
        let mut seen = std::collections::HashSet::new();
        for (name, u) in m {
            let Some(u) = u.as_str().filter(|u| u.starts_with("http")) else { continue };
            if !seen.insert(u.to_string()) {
                continue;
            }
            if u.contains(".m3u8") {
                out.push(Format::hls(&format!("hls-{name}"), u));
            } else if !u.contains(".f4m") {
                out.push(Format::http(name, u, "mp4"));
            }
        }
    }
    for s in options.pointer("/live_streams/hls").and_then(Value::as_array).into_iter().flatten() {
        if let Some(u) = jstr(s, &["url"]) {
            out.push(Format::hls("hls-live", &u));
        }
    }
    out
}

/// The variants of an HLS master as formats of their own, read here as yt-dlp does: the balancer that serves the
/// master (`bl.rutube.ru`) drops connections now and then, so it is asked once, with a few tries, and the download
/// goes straight to the CDN's media playlists. The master itself when it can't be read.
async fn variants(http: &Http, f: Format) -> Vec<Format> {
    use crate::http_dl::stream::hls;
    if f.protocol != crate::extract::Protocol::M3u8 || f.format_id == "hls-live" {
        return vec![f];
    }
    for _ in 0..3 {
        match http.get_text(&f.url, &[("Referer", "https://rutube.ru/")]).await {
            Ok((base, text)) => {
                let Ok(hls::Doc::Master(m)) = hls::parse(&text, &base) else { break };
                let out: Vec<Format> = m.variants.iter().map(|v| variant_format(v)).collect();
                if out.is_empty() {
                    break;
                }
                return out;
            }
            Err(e) if e.code == "NETWORK" => continue,
            Err(_) => break,
        }
    }
    vec![f]
}

fn variant_format(v: &crate::http_dl::stream::hls::Variant) -> Format {
    let label = match v.height {
        Some(h) => format!("hls-{h}p"),
        None => format!("hls-{}", v.bandwidth / 1000),
    };
    let mut f = Format::hls(&label, &v.uri);
    f.width = v.width;
    f.height = v.height;
    f.tbr = Some(v.avg_bandwidth.unwrap_or(v.bandwidth) as f64 / 1000.0);
    (f.vcodec, f.acodec) = v.codecs.as_deref().map(crate::extract::util::split_codecs).unwrap_or((None, None));
    // A media playlist: its one variant.
    f.variant_id = Some(crate::http_dl::stream::plan::SINGLE_VARIANT_ID.to_string());
    f
}

fn subtitles_from(options: &Value) -> BTreeMap<String, Vec<Subtitle>> {
    let mut subs: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for c in options["captions"].as_array().into_iter().flatten() {
        let Some(u) = jstr(c, &["file"]) else { continue };
        let ext = crate::extract::util::url_ext(&u).unwrap_or_else(|| "srt".into());
        subs.entry(jstr(c, &["code"]).unwrap_or_else(|| "ru".into())).or_default().push(Subtitle { url: u, ext, name: jstr(c, &["langTitle"]) });
    }
    subs
}

/// A Rutube video list: tags (`/tags/video/<n>`), a person's videos (`/video/person/<n>`), playlists (`/plst/<n>`),
/// channels (`/channel/<n>[/videos|/shorts]`, `/u/<slug>[/...]`).
enum List {
    Tags(String),
    Person(String),
    Playlist(String),
    /// (channel id or slug, is slug, section)
    Channel(String, bool, Option<String>),
}

fn list_kind(url: &str) -> Option<List> {
    if host(url) != "rutube.ru" {
        return None;
    }
    let p = path_parts(url);
    let rest: Vec<&str> = p.iter().map(String::as_str).collect();
    let num = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
    let section = |s: Option<&&str>| s.filter(|s| matches!(**s, "videos" | "shorts" | "playlists")).map(|s| s.to_string());
    Some(match rest.as_slice() {
        ["tags", "video", id, ..] if num(id) => List::Tags(id.to_string()),
        ["video", "person", id, ..] if num(id) => List::Person(id.to_string()),
        ["plst", id, ..] if num(id) => List::Playlist(id.to_string()),
        ["channel", id, more @ ..] if num(id) => List::Channel(id.to_string(), false, section(more.first())),
        ["u", slug, more @ ..] if slug.chars().all(|c| c.is_alphanumeric() || c == '_') => List::Channel(slug.to_string(), true, section(more.first())),
        _ => return None,
    })
}

async fn list(http: &Http, url: &str, kind: List) -> Result<Extracted> {
    let (id, first, title, extractor) = match kind {
        List::Tags(id) => (id.clone(), format!("https://rutube.ru/api/tags/video/{id}/?page=1&format=json"), None, "rutube:tags"),
        List::Person(id) => (id.clone(), format!("https://rutube.ru/api/video/person/{id}/?page=1&format=json"), None, "rutube:person"),
        List::Playlist(id) => {
            let meta = http.get_json(&format!("https://rutube.ru/api/playlist/custom/{id}/?format=json"), &[]).await.unwrap_or_default();
            (id.clone(), format!("https://rutube.ru/api/playlist/custom/{id}/videos?page=1&format=json"), jstr(&meta, &["title"]), "rutube:playlist")
        }
        List::Channel(key, is_slug, section) => {
            if section.as_deref() == Some("playlists") {
                return Err(ExtractError::unsupported(url));
            }
            let cid = if is_slug {
                // `/u/<slug>`: the channel id is in the page's redux state.
                let (_, page) = http.get_text(url, &[]).await?;
                Regex::new(r#"channelIdBySlug[^{]*\{[^}]*?"channel_id"\s*:\s*(\d+)"#)
                    .ok()
                    .and_then(|r| r.captures(&page).map(|c| c[1].to_string()))
                    .or_else(|| Regex::new(r#""channel_id"\s*:\s*(\d+)"#).ok().and_then(|r| r.captures(&page).map(|c| c[1].to_string())))
                    .ok_or_else(|| ExtractError::unavailable("Rutube: channel not found"))?
            } else {
                key
            };
            let origin = match section.as_deref() {
                Some("videos") => "rtb,rst,ifrm,rspa",
                Some("shorts") => "rshorts",
                _ => "",
            };
            let id = match &section {
                Some(s) => format!("{cid}_{s}"),
                None => cid.clone(),
            };
            (id, format!("https://rutube.ru/api/video/person/{cid}/?page=1&format=json&origin__type={}", crate::extract::util::enc(origin)), None, "rutube:channel")
        }
    };
    let mut entries = Vec::new();
    let mut next = Some(first);
    let mut uploader = None;
    // The API is slow (seconds a page) and tags hold thousands of videos: the first 20 pages.
    for _ in 0..20 {
        let Some(u) = next.take() else { break };
        let page = http.get_json(&u, &[]).await?;
        let results = page["results"].as_array().cloned().unwrap_or_default();
        if results.is_empty() {
            break;
        }
        for r in &results {
            let Some(v) = jstr(r, &["video_url"]) else { continue };
            uploader = uploader.or_else(|| jstr(r, &["author", "name"]));
            entries.push(crate::extract::Entry {
                url: v,
                id: jstr(r, &["id"]),
                title: jstr(r, &["title"]),
                duration: jnum(r, &["duration"]),
                uploader: jstr(r, &["author", "name"]),
            });
        }
        if page["has_next"] == true {
            next = jstr(&page, &["next"]);
        }
    }
    Ok(Extracted::Playlist(crate::extract::Playlist {
        title: title.or_else(|| uploader.clone()).unwrap_or_else(|| id.clone()),
        id,
        extractor: extractor.into(),
        webpage_url: url.to_string(),
        uploader,
        entries,
    }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(kind) = list_kind(url) {
        return list(http, url, kind).await;
    }
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let key = private_key(url).map(|p| format!("&p={}", crate::extract::util::enc(&p))).unwrap_or_default();
    let (status, video) = http.get_json_status(&format!("https://rutube.ru/api/video/{id}/?format=json{key}"), &[]).await?;
    if status == 404 {
        return Err(ExtractError::unavailable("Rutube: video not found"));
    }
    if status >= 400 {
        let why = jstr(&video, &["detail"]).or_else(|| jstr(&video, &["message"])).unwrap_or_else(|| format!("HTTP {status}"));
        return Err(if status == 401 { ExtractError::login(format!("Rutube: {why}")) } else { ExtractError::unavailable(format!("Rutube: {why}")) });
    }
    // An old numeric embed id resolves to the real one here.
    let id = jstr(&video, &["id"]).unwrap_or(id);
    let options = http
        .get_json(&format!("https://rutube.ru/api/play/options/{id}/?format=json&no_404=true{key}"), &[("Referer", "https://rutube.ru/")])
        .await?;
    if jstr(&options, &["detail", "type"]).as_deref() == Some("blocking_rule") {
        let msg = options.pointer("/detail/languages").and_then(Value::as_array).and_then(|l| l.iter().find_map(|x| jstr(x, &["title"])));
        return Err(ExtractError::new("GEO_BLOCKED", format!("Rutube: {}", msg.unwrap_or_else(|| "blocked in this region".into()))));
    }
    if options["acl_access"]["allowed"].as_bool() == Some(false) {
        return Err(ExtractError::unavailable(format!("Rutube: {}", jstr(&options, &["acl_access", "err_text"]).unwrap_or_else(|| "access denied".into()))));
    }
    if jstr(&options, &["drm_token"]).is_some() {
        return Err(ExtractError::drm("Rutube"));
    }
    let mut formats = Vec::new();
    for f in formats_from(&options) {
        // `default` and `m3u8` can be two signatures of one master: the same variants twice.
        for v in variants(http, f).await {
            if !formats.iter().any(|x: &Format| x.format_id == v.format_id) {
                formats.push(v);
            }
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Rutube returned no streams (paid, private or removed)"));
    }
    let ts = jstr(&video, &["created_ts"]).and_then(|t| unix_from_iso(&t));
    let is_live = video["is_livestream"].as_bool();
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(&video, &["title"]).or_else(|| jstr(&options, &["title"])).unwrap_or_else(|| id.clone()),
        extractor: "rutube".into(),
        webpage_url: jstr(&video, &["video_url"]).unwrap_or_else(|| format!("https://rutube.ru/video/{id}/")),
        description: jstr(&video, &["description"]),
        uploader: jstr(&video, &["author", "name"]),
        uploader_id: jstr(&video, &["author", "id"]),
        duration: jnum(&video, &["duration"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        view_count: jnum(&video, &["hits"]).map(|x| x as u64),
        thumbnail: jstr(&video, &["thumbnail_url"]),
        age_limit: video["is_adult"].as_bool().map(|a| if a { 18 } else { 0 }),
        is_live,
        tags: video["tags"].as_array().into_iter().flatten().filter_map(|t| jstr(t, &["name"]).or_else(|| t.as_str().map(str::to_string))).collect(),
        subtitles: subtitles_from(&options),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_options() {
        assert_eq!(video_id("https://rutube.ru/video/3eac3b4561676c17df9132a9a1e62e3e/").as_deref(), Some("3eac3b4561676c17df9132a9a1e62e3e"));
        assert_eq!(video_id("https://rutube.ru/play/embed/a10e53b86e8f349080f718582ce4c661").as_deref(), Some("a10e53b86e8f349080f718582ce4c661"));
        assert_eq!(video_id("https://rutube.ru/video/private/884fb55f07a97ab673c7d654553e0f48/?p=x2Q").as_deref(), Some("884fb55f07a97ab673c7d654553e0f48"));
        assert_eq!(video_id("https://rutube.ru/live/video/c58f502c7bb34a8fcdd976b221fca292/").as_deref(), Some("c58f502c7bb34a8fcdd976b221fca292"));
        assert_eq!(video_id("https://rutube.ru/play/embed/6722881").as_deref(), Some("6722881"));
        assert_eq!(video_id("https://rutube.ru/video/person/123/"), None);
        assert_eq!(video_id("https://rutube.ru/channel/23491359/"), None);
        assert!(matches!(list_kind("https://rutube.ru/tags/video/1800/"), Some(List::Tags(i)) if i == "1800"));
        assert!(matches!(list_kind("https://rutube.ru/video/person/313878/"), Some(List::Person(i)) if i == "313878"));
        assert!(matches!(list_kind("https://rutube.ru/plst/308547/"), Some(List::Playlist(i)) if i == "308547"));
        assert!(matches!(list_kind("https://rutube.ru/channel/639184/videos/"), Some(List::Channel(i, false, Some(s))) if i == "639184" && s == "videos"));
        assert!(matches!(list_kind("https://rutube.ru/channel/25902603/"), Some(List::Channel(_, false, None))));
        assert!(matches!(list_kind("https://rutube.ru/u/rutube/videos/"), Some(List::Channel(s, true, _)) if s == "rutube"));
        assert!(list_kind("https://rutube.ru/video/3eac3b4561676c17df9132a9a1e62e3e/").is_none());
        let o = serde_json::json!({
            "video_balancer": {"default": "https://bl.rutube.ru/route/x.m3u8?a=1", "m3u8": "https://bl.rutube.ru/route/x.m3u8?a=1"},
            "captions": [{"code": "ru", "file": "https://pic.rtbcdn.ru/subtitle/a.srt", "langTitle": "Русский"}]
        });
        assert_eq!(formats_from(&o).len(), 1);
        assert_eq!(subtitles_from(&o)["ru"][0].ext, "srt");
        let master = "#EXTM3U\n#EXT-X-STREAM-INF:PROGRAM-ID=1,BANDWIDTH=427000,FRAME-RATE=30,CODECS=\"avc1.42c01f, mp4a.40.2\",RESOLUTION=432x232\nhttps://river-4-483.rtbcdn.ru/hls-vod/a/b.mp4.m3u8?i=432x232_427\n";
        let crate::http_dl::stream::hls::Doc::Master(m) = crate::http_dl::stream::hls::parse(master, "https://bl.rutube.ru/route/x.m3u8").unwrap() else { panic!() };
        let f = variant_format(&m.variants[0]);
        assert_eq!((f.format_id.as_str(), f.height, f.acodec.as_deref()), ("hls-232p", Some(232), Some("mp4a.40.2")));
    }
}
