//! Channel One Russia (`1tv.ru`, `sport1tv.ru`): a programme or news page's videos from the site's `/playlist` JSON
//! (one item, or a news release's stories as a playlist; `<page>#dx-item=<uid>` opens one), and the live channel
//! (`1tv.ru/live`, DASH). Pages carry the playlist link in `data-playlist-url` (older layout) or name the item's
//! `uid` / the release's `releaseId` in their Next.js data.

use crate::extract::util::{host, html_unescape, jnum, jstr, meta, path_parts, url_ext, url_join};
use crate::extract::{Chapter, ExtractError, Extracted, Format, Http, Entry, Media, Playlist, Result};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

const ITEM: &str = "#dx-item=";

fn is_live(url: &str) -> bool {
    host(url) == "1tv.ru" && path_parts(url).first().is_some_and(|p| p == "live")
}

pub fn matches(url: &str) -> bool {
    if !url.starts_with("http") {
        return false;
    }
    let h = host(url);
    if h != "1tv.ru" && h != "sport1tv.ru" {
        return false;
    }
    // `(?:[^/?#]+/)+(?P<id>[^/?#]+)`: at least two path segments; `/live` is the live channel.
    path_parts(url).len() >= 2 || is_live(url)
}

/// Where the page's playlist JSON is.
fn playlist_url(page: &str, html: &str) -> Option<String> {
    static LEGACY: OnceLock<Regex> = OnceLock::new();
    static RELEASE: OnceLock<Regex> = OnceLock::new();
    static ITEM_UID: OnceLock<Regex> = OnceLock::new();
    let legacy = LEGACY.get_or_init(|| Regex::new(r#"data-playlist-url=(?:"([^"]+)"|'([^']+)')"#).unwrap());
    if let Some(c) = legacy.captures(html) {
        let u = c.get(1).or(c.get(2)).unwrap().as_str();
        return Some(url_join(page, &html_unescape(u)));
    }
    let release = RELEASE.get_or_init(|| Regex::new(r#"\\?"releaseId\\?":(\d+)"#).unwrap());
    if let Some(c) = release.captures(html) {
        return Some(format!("https://www.1tv.ru/playlist?admin=0&sort=none&release_id={}", &c[1]));
    }
    let item = ITEM_UID.get_or_init(|| Regex::new(r#"\\?"item\\?":\{\\?"uid\\?":(\d+)"#).unwrap());
    item.captures(html)
        .map(|c| format!("https://www.1tv.ru/playlist?admin=0&single=true&sort=none&video_id={}", &c[1]))
}

/// The item uids a playlist link asks for (`video_id`, `videos_ids[]`, `news_ids[]`).
fn wanted_ids(playlist: &str) -> Vec<String> {
    let Ok(u) = url::Url::parse(playlist) else { return vec![] };
    for key in ["video_id", "videos_ids[]", "news_ids[]"] {
        let ids: Vec<String> = u.query_pairs().filter(|(k, _)| k == key).map(|(_, v)| v.into_owned()).collect();
        if !ids.is_empty() {
            return ids;
        }
    }
    vec![]
}

fn uid(item: &Value) -> Option<String> {
    match &item["uid"] {
        Value::Number(n) => Some(n.to_string()),
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        _ => None,
    }
}

fn item_id(item: &Value) -> Option<String> {
    match &item["id"] {
        Value::Number(n) => Some(n.to_string()),
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        _ => uid(item),
    }
}

fn formats(item: &Value) -> Vec<Format> {
    static TBR: OnceLock<Regex> = OnceLock::new();
    let tbr_re = TBR.get_or_init(|| Regex::new(r"_(\d{3,})\.[a-z0-9]+(?:$|[?#])").unwrap());
    let mut out = Vec::new();
    for s in item["sources"].as_array().into_iter().flatten() {
        let Some(src) = jstr(s, &["src"]).filter(|u| u.starts_with("http")) else { continue };
        let ty = jstr(s, &["type"]).unwrap_or_default().to_ascii_lowercase();
        let ext = if ty.contains("mpegurl") {
            "m3u8".to_string()
        } else if ty.contains("dash") {
            "mpd".to_string()
        } else {
            url_ext(&src).unwrap_or_else(|| "mp4".into())
        };
        match ext.as_str() {
            "m3u8" => out.push(Format::hls("hls", &src)),
            "mpd" => out.push(Format::dash("dash", &src)),
            _ => {
                let tbr = tbr_re.captures(&src).map(|c| c[1].to_string());
                let id = match &tbr {
                    Some(t) => format!("http-{ext}-{t}"),
                    None => format!("http-{ext}"),
                };
                let mut f = Format::http(&id, &src, &ext);
                f.tbr = tbr.and_then(|t| t.parse().ok());
                // The http files' quality labels may be wrong (yt-dlp ranks them below HLS).
                f.preference = Some(-10);
                out.push(f);
            }
        }
    }
    out
}

fn media(item: &Value, page: &str) -> Media {
    let id = item_id(item).unwrap_or_default();
    let ts = jnum(item, &["dvr_begin_at"]).map(|t| t as i64);
    let upload_date = jstr(item, &["date_air"])
        .map(|d| d.replace('-', ""))
        .filter(|d| d.len() == 8 && d.chars().all(|c| c.is_ascii_digit()))
        .or_else(|| ts.map(crate::extract::util::date_from_unix));
    let chapters = item["episodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| {
            Some(Chapter {
                start_time: jnum(e, &["from"])?,
                end_time: jnum(e, &["to"]).unwrap_or(0.0),
                title: html_unescape(&jstr(e, &["name"]).unwrap_or_default()),
            })
        })
        .collect();
    Media {
        title: jstr(item, &["title"]).unwrap_or_else(|| id.clone()),
        id,
        extractor: "1tv".into(),
        webpage_url: page.to_string(),
        thumbnail: jstr(item, &["poster"]).filter(|u| u.starts_with("http")),
        timestamp: ts,
        upload_date,
        duration: jnum(item, &["duration"]),
        age_limit: jnum(item, &["age_restriction"]).map(|a| a as u32),
        chapters,
        formats: formats(item),
        ..Default::default()
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if is_live(url) {
        return live(http, url).await;
    }
    let (page, want) = match url.split_once(ITEM) {
        Some((p, i)) => (p.to_string(), Some(i.to_string())),
        None => (url.to_string(), None),
    };
    let (_, html) = http.get_text(&page, &[]).await?;
    let pl = playlist_url(&page, &html).ok_or_else(|| ExtractError::unavailable("1tv: no video on this page"))?;
    let ids = wanted_ids(&pl);
    let data = http.get_json(&pl, &[("Referer", &page)]).await?;
    let items: Vec<&Value> = data
        .as_array()
        .into_iter()
        .flatten()
        .filter(|v| uid(v).is_some_and(|u| ids.is_empty() || ids.contains(&u)))
        .collect();
    if let Some(w) = want {
        let item = items
            .iter()
            .find(|v| uid(v).as_deref() == Some(w.as_str()) || item_id(v).as_deref() == Some(w.as_str()))
            .ok_or_else(|| ExtractError::unavailable("1tv: that item is not on this page"))?;
        return finish(media(item, &format!("{page}{ITEM}{w}")));
    }
    match items.as_slice() {
        [] => Err(ExtractError::unavailable("1tv: no video on this page")),
        [one] => finish(media(one, &page)),
        many => {
            let display = path_parts(&page).last().cloned().unwrap_or_default();
            Ok(Extracted::Playlist(Playlist {
                id: display,
                title: meta(&html, &["og:title"]).unwrap_or_default(),
                extractor: "1tv".into(),
                webpage_url: page.clone(),
                uploader: None,
                entries: many
                    .iter()
                    .map(|v| Entry {
                        url: format!("{page}{ITEM}{}", uid(v).unwrap_or_default()),
                        id: item_id(v),
                        title: jstr(v, &["title"]),
                        duration: jnum(v, &["duration"]),
                        uploader: None,
                    })
                    .collect(),
            }))
        }
    }
}

fn finish(m: Media) -> Result<Extracted> {
    if m.formats.is_empty() {
        return Err(ExtractError::unavailable("1tv: this video has no streams (it may be unavailable in your country)"));
    }
    Ok(Extracted::Video(m))
}

async fn live(http: &Http, url: &str) -> Result<Extracted> {
    let title = match http.get_text(url, &[]).await {
        Ok((_, html)) => crate::extract::util::html_title(&html),
        Err(_) => None,
    };
    let v = http.get_json("https://stream.1tv.ru/api/playlist/1tvch-v1_as_array.json", &[("Referer", url)]).await?;
    let mpd = v["mpd"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .find(|u| u.starts_with("http"))
        .ok_or_else(|| ExtractError::unavailable("1tv: the live channel gave no stream"))?;
    Ok(Extracted::Video(Media {
        id: "live".into(),
        title: title.unwrap_or_else(|| "Первый канал. Прямой эфир".into()),
        extractor: "1tv:live".into(),
        webpage_url: url.to_string(),
        is_live: Some(true),
        formats: vec![Format::dash("dash", mpd)],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert!(matches("https://www.1tv.ru/shows/naedine-so-vsemi/vypuski/gost-lyudmila-senchina-naedine-so-vsemi-vypusk-ot-12-02-2015"));
        assert!(matches("https://www.1tv.ru/news/issue/2016-12-01/14:00"));
        assert!(matches("https://www.sport1tv.ru/sport/chempionat-rossii-po-figurnomu-kataniyu-2025"));
        assert!(matches("https://www.1tv.ru/live"));
        assert!(is_live("https://www.1tv.ru/live"));
        assert!(!is_live("https://www.1tv.ru/shows/a/b"));
        assert!(!matches("https://www.1tv.ru/shows"));
        assert!(!matches("https://example.com/shows/a"));
    }

    #[test]
    fn playlist_links() {
        let page = "https://www.1tv.ru/shows/a/b";
        assert_eq!(
            playlist_url(page, r#"<div data-playlist-url="/playlist?admin=0&amp;single=true&amp;video_id=40061">"#).as_deref(),
            Some("https://www.1tv.ru/playlist?admin=0&single=true&video_id=40061")
        );
        assert_eq!(
            playlist_url(page, r#"[\"$\",{\"item\":{\"uid\":40061,\"type\":12}}]"#).as_deref(),
            Some("https://www.1tv.ru/playlist?admin=0&single=true&sort=none&video_id=40061")
        );
        assert_eq!(
            playlist_url(page, r#"{\"title\":\"Время\",\"releaseId\":11460,\"mainNewsId\":null}"#).as_deref(),
            Some("https://www.1tv.ru/playlist?admin=0&sort=none&release_id=11460")
        );
        assert_eq!(wanted_ids("https://www.1tv.ru/playlist?admin=0&video_id=40061"), vec!["40061"]);
        assert_eq!(wanted_ids("https://www.1tv.ru/playlist?news_ids%5B%5D=1&news_ids%5B%5D=2"), vec!["1", "2"]);
        assert!(wanted_ids("https://www.1tv.ru/playlist?release_id=1").is_empty());
    }

    #[test]
    fn item_parsing() {
        let item: Value = serde_json::from_str(r#"{"id":40049,"uid":40061,"title":"Гость","duration":2694,"date_air":"2015-02-12",
            "poster":"https://static.1tv.ru/a.JPG","dvr_begin_at":null,"episodes":[{"from":10,"to":20,"name":"A &amp; B"}],
            "sources":[{"src":"https://balancer-vod.1tv.ru/x.mp4,.urlset/master.m3u8","type":"application/x-mpegURL"},
                       {"src":"https://balancer-vod.1tv.ru/x_950.mp4","type":"video/mp4"}]}"#).unwrap();
        let m = media(&item, "https://www.1tv.ru/a/b");
        assert_eq!(m.id, "40049");
        assert_eq!(m.upload_date.as_deref(), Some("20150212"));
        assert_eq!(m.duration, Some(2694.0));
        assert_eq!(m.chapters[0].title, "A & B");
        assert_eq!(m.formats.len(), 2);
        assert_eq!(m.formats[0].format_id, "hls");
        assert_eq!(m.formats[1].format_id, "http-mp4-950");
        assert_eq!(m.formats[1].tbr, Some(950.0));
    }
}
