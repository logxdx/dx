//! BanBye: a video (`banbye.com/watch/<id>`, or a playlist with `?playlistId=<id>`) and a channel
//! (`banbye.com/channel/<id>`, or one of its playlists with `?playlist=<id>`). yt-dlp reads `api.banbye.com`; when
//! this was ported that API answered `not_found` for everything, so dx falls back to the watch page's JSON-LD (its HLS
//! master `contentUrl`) and to the channel page's video links.

use super::common::cap;
use crate::extract::util::{date_from_unix, jnum, jstr, json_ld, parse_duration, query_param, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Thumbnail};
use serde_json::Value;

const API: &str = "https://api.banbye.com";

#[derive(Debug, PartialEq)]
enum Kind {
    Video(String),
    Channel(String),
    Playlist(String),
}

fn kind(url: &str) -> Option<Kind> {
    if let Some(v) = cap(r"^https?://(?:www\.)?banbye\.com/(?:en/)?watch/([\w-]+)", url, "") {
        return Some(match query_param(url, "playlistId").filter(|p| !p.is_empty()) {
            Some(p) => Kind::Playlist(p),
            None => Kind::Video(v),
        });
    }
    let c = cap(r"^https?://(?:www\.)?banbye\.com/(?:en/)?channel/(\w+)", url, "")?;
    Some(match query_param(url, "playlist").filter(|p| !p.is_empty()) {
        Some(p) => Kind::Playlist(p),
        None => Kind::Channel(c),
    })
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn video_entry(id: &str, title: Option<String>) -> Entry {
    Entry { url: format!("https://banbye.com/watch/{id}"), id: Some(id.to_string()), title, ..Default::default() }
}

/// The API's video answer and its `/url` answer as media.
fn api_media(id: &str, data: &Value, urls: &Value) -> Media {
    let mut formats: Vec<Format> = Vec::new();
    if let Some(m) = jstr(urls, &["src", "hls", "masterPlaylist"]).filter(|u| u.starts_with("http")) {
        formats.push(Format::hls("hls", &m));
    }
    for kind in ["mp4", "hls"] {
        for (q, u) in urls["src"][kind]["levels"].as_object().into_iter().flatten() {
            let Some(u) = u.as_str().filter(|u| u.starts_with("http")) else { continue };
            if formats.iter().any(|f| f.url == u) {
                continue;
            }
            let mut f = if u.contains(".m3u8") { Format::hls(&format!("hls-{q}"), u) } else { Format::http(q, u, "mp4") };
            f.height = q.trim_end_matches('p').parse().ok();
            formats.push(f);
        }
    }
    let ts = jstr(data, &["publishedAt"]).and_then(|t| unix_from_iso(&t));
    Media {
        id: id.to_string(),
        title: jstr(data, &["title"]).unwrap_or_else(|| id.to_string()),
        extractor: "BanBye".into(),
        webpage_url: format!("https://banbye.com/watch/{id}"),
        description: jstr(data, &["desc"]),
        uploader: jstr(data, &["channel", "name"]),
        channel_id: jstr(data, &["channelId"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jnum(data, &["duration"]),
        view_count: jnum(data, &["views"]).map(|n| n as u64),
        like_count: jnum(data, &["likes"]).map(|n| n as u64),
        tags: data["tags"].as_array().map(|a| a.iter().filter_map(|t| t.as_str().map(str::to_string)).collect()).unwrap_or_default(),
        thumbnails: [48, 96, 144, 240, 512, 1080].iter().map(|q| Thumbnail { url: format!("https://cdn.banbye.com/video/{id}/{q}.webp"), width: None, height: Some(*q) }).collect(),
        thumbnail: Some(format!("https://cdn.banbye.com/video/{id}/1080.webp")),
        formats,
        ..Default::default()
    }
}

/// The watch page's JSON-LD VideoObject as media.
fn page_media(id: &str, html: &str) -> Option<Media> {
    let ld = json_ld(html).into_iter().find(|v| v["@type"] == "VideoObject")?;
    let src = jstr(&ld, &["contentUrl"]).filter(|u| u.starts_with("http"))?;
    let ts = jstr(&ld, &["uploadDate"]).and_then(|t| unix_from_iso(&t));
    Some(Media {
        id: id.to_string(),
        title: jstr(&ld, &["name"]).unwrap_or_else(|| id.to_string()),
        extractor: "BanBye".into(),
        webpage_url: format!("https://banbye.com/watch/{id}"),
        description: jstr(&ld, &["description"]),
        uploader: jstr(&ld, &["author", "name"]).or_else(|| jstr(&ld, &["publisher", "name"])),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jstr(&ld, &["duration"]).and_then(|d| parse_duration(&d)),
        thumbnail: jstr(&ld, &["thumbnailUrl", "0"]).or_else(|| jstr(&ld, &["thumbnailUrl"])),
        tags: jstr(&ld, &["keywords"]).map(|k| k.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()).unwrap_or_default(),
        formats: vec![crate::extract::Format::hls("hls", &src)],
        ..Default::default()
    })
}

/// The distinct `/watch/<id>` links of a page, in order.
fn watch_links(html: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let Ok(re) = crate::extract::util::regex_cached(r#"href="/(?:en/)?watch/([\w-]+)""#) else { return out };
    for c in re.captures_iter(html) {
        if !out.contains(&c[1].to_string()) {
            out.push(c[1].to_string());
        }
    }
    out
}

async fn playlist(http: &Http, id: &str) -> Result<Extracted> {
    let d = http.get_json(&format!("{API}/playlists/{id}"), &[]).await.map_err(|e| if e.code == "NOT_FOUND" { ExtractError::unavailable("BanBye: no such playlist") } else { e })?;
    let ids = d["videoIds"].as_array().ok_or_else(|| ExtractError::unavailable("BanBye: no such playlist"))?;
    Ok(Extracted::Playlist(Playlist {
        id: id.to_string(),
        title: jstr(&d, &["name"]).unwrap_or_else(|| id.to_string()),
        extractor: "BanByeChannel".into(),
        webpage_url: format!("https://banbye.com/channel/?playlist={id}"),
        uploader: None,
        entries: ids.iter().filter_map(|v| v.as_str()).map(|v| video_entry(v, None)).collect(),
    }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Playlist(p) => playlist(http, &p).await,
        Kind::Video(id) => {
            let api = async {
                let data = http.get_json(&format!("{API}/videos/{id}"), &[]).await.ok().filter(|d| d["error"].is_null())?;
                let urls = http.post_empty(&format!("{API}/videos/{id}/url"), &[]).await.ok()?;
                Some(api_media(&id, &data, &urls)).filter(|m| !m.formats.is_empty())
            };
            if let Some(m) = api.await {
                return Ok(Extracted::Video(m));
            }
            let (_, html) = http.get_text(&format!("https://banbye.com/watch/{id}"), &[]).await?;
            page_media(&id, &html).map(Extracted::Video).ok_or_else(|| ExtractError::unavailable("BanBye: no such video"))
        }
        Kind::Channel(c) => {
            if let Ok(ch) = http.get_json(&format!("{API}/channels/{c}"), &[]).await {
                if ch["error"].is_null() && ch["videoCount"].is_number() {
                    let count = jnum(&ch, &["videoCount"]).unwrap_or(0.0) as usize;
                    let mut entries = Vec::new();
                    for page in 0..count.div_ceil(100) {
                        let d = http.get_json(&format!("{API}/videos?channelId={c}&sort=new&limit=100&offset={}", page * 100), &[]).await?;
                        entries.extend(d["items"].as_array().into_iter().flatten().filter_map(|v| Some(video_entry(&jstr(v, &["_id"])?, jstr(v, &["title"])))));
                    }
                    return Ok(Extracted::Playlist(Playlist {
                        id: c.clone(),
                        title: jstr(&ch, &["name"]).unwrap_or(c.clone()),
                        extractor: "BanByeChannel".into(),
                        webpage_url: format!("https://banbye.com/channel/{c}"),
                        uploader: jstr(&ch, &["name"]),
                        entries,
                    }));
                }
            }
            let (_, html) = http.get_text(&format!("https://banbye.com/channel/{c}"), &[]).await?;
            let title = crate::extract::util::html_title(&html).map(|t| t.trim_end_matches(" — BanBye").to_string());
            let entries: Vec<Entry> = watch_links(&html).iter().map(|v| video_entry(v, None)).collect();
            if entries.is_empty() {
                return Err(ExtractError::unavailable("BanBye: no videos on this channel page"));
            }
            Ok(Extracted::Playlist(Playlist {
                id: c.clone(),
                title: title.clone().unwrap_or(c.clone()),
                extractor: "BanByeChannel".into(),
                webpage_url: format!("https://banbye.com/channel/{c}"),
                uploader: title,
                entries,
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls() {
        assert_eq!(kind("https://banbye.com/watch/v_ytfmvkVYLE8T"), Some(Kind::Video("v_ytfmvkVYLE8T".into())));
        assert_eq!(kind("https://banbye.com/watch/v_2JjQtqjKUE_F?playlistId=p_Ld82N6gBw_OJ"), Some(Kind::Playlist("p_Ld82N6gBw_OJ".into())));
        assert_eq!(kind("https://banbye.com/channel/ch_wrealu24"), Some(Kind::Channel("ch_wrealu24".into())));
        assert_eq!(kind("https://banbye.com/channel/ch_wrealu24?playlist=p_Ld82N6gBw_OJ"), Some(Kind::Playlist("p_Ld82N6gBw_OJ".into())));
        assert!(!matches("https://banbye.com/"));
    }

    #[test]
    fn parsing() {
        let html = r#"<a href="/watch/v_a1">x</a><a href="/watch/v_b2">y</a><a href="/watch/v_a1">z</a>
<script type="application/ld+json">{"@type":"VideoObject","name":"N","contentUrl":"https://media.banbye.net/video/v_a1/live/g1/master.m3u8","duration":"PT20M4S","uploadDate":"2026-12-22T11:51:34.467Z","thumbnailUrl":["https://t/1080.webp"]}</script>"#;
        assert_eq!(watch_links(html), vec!["v_a1".to_string(), "v_b2".to_string()]);
        let m = page_media("v_a1", html).unwrap();
        assert_eq!(m.duration, Some(1204.0));
        assert_eq!(m.upload_date.as_deref(), Some("20261222"));
        assert_eq!(m.thumbnail.as_deref(), Some("https://t/1080.webp"));
        let a = api_media("v_x", &json!({"title": "T"}), &json!({"src": {"hls": {"masterPlaylist": "https://c/m.m3u8", "levels": {"720": "https://c/720.m3u8"}}, "mp4": {"levels": {"480": "https://c/480.mp4"}}}}));
        assert_eq!(a.formats.len(), 3);
        assert_eq!(a.formats[1].height, Some(480));
    }
}
