//! El País (`elpais.com/.../<id>.html` and its subdomains): the article's video(s), from the JSON-LD `VideoObject`
//! (`contentUrl`), or the older pages' `url_cache` player variables. Several videos make a playlist whose entries point
//! back at the page (`#dx-item=<n>`).

use super::common::{item_link, search, search_html, split_item};
use crate::extract::util::{date_from_iso, host, json_ld, jstr, meta, parse_duration, path_parts, url_ext};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;

pub fn matches(url: &str) -> bool {
    page_id(&split_item(url).0).is_some()
}

fn page_id(url: &str) -> Option<String> {
    let h = host(url);
    if !(h == "elpais.com" || h.ends_with(".elpais.com")) {
        return None;
    }
    let p = path_parts(url);
    if p.len() < 2 {
        return None;
    }
    p.last()?.strip_suffix(".html").filter(|s| !s.is_empty()).map(str::to_string)
}

/// `P00DT00H00M42S` (with a day part) as seconds.
fn iso_duration(s: &str) -> Option<f64> {
    let s = s.trim();
    let rest = s.strip_prefix('P')?;
    let (days, time) = rest.split_once('T').unwrap_or((rest, ""));
    let d: f64 = days.strip_suffix('D').map(|d| d.parse().unwrap_or(0.0)).unwrap_or(0.0);
    Some(d * 86400.0 + if time.is_empty() { 0.0 } else { parse_duration(&format!("PT{time}"))? })
}

/// Every `VideoObject` with a `contentUrl` in the page's JSON-LD (top level or an article's `video`).
fn ld_videos(html: &str) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    let mut push = |v: &Value| {
        let is_video = match &v["@type"] {
            Value::String(t) => t == "VideoObject",
            Value::Array(a) => a.iter().any(|t| t == "VideoObject"),
            _ => false,
        };
        if is_video && jstr(v, &["contentUrl"]).is_some() && !out.iter().any(|o| o["contentUrl"] == v["contentUrl"]) {
            out.push(v.clone());
        }
    };
    for ld in json_ld(html) {
        push(&ld);
        match &ld["video"] {
            Value::Array(a) => a.iter().for_each(&mut push),
            v @ Value::Object(_) => push(v),
            _ => {}
        }
    }
    out
}

fn format_for(u: &str) -> Format {
    if url_ext(u).as_deref() == Some("m3u8") {
        Format::hls("hls", u)
    } else {
        Format::http("http", u, &url_ext(u).unwrap_or_else(|| "mp4".into()))
    }
}

fn media_from_ld(v: &Value, id: String, page: &str) -> Media {
    let u = jstr(v, &["contentUrl"]).unwrap_or_default();
    let thumb = match &v["thumbnailUrl"] {
        Value::Array(a) => a.first().and_then(Value::as_str).map(str::to_string),
        Value::String(s) => Some(s.clone()),
        _ => None,
    };
    Media {
        title: jstr(v, &["name"]).unwrap_or_else(|| id.clone()),
        id,
        extractor: "elpais".into(),
        webpage_url: page.to_string(),
        description: jstr(v, &["description"]),
        thumbnail: thumb,
        duration: jstr(v, &["duration"]).as_deref().and_then(iso_duration),
        upload_date: jstr(v, &["uploadDate"]).as_deref().and_then(date_from_iso),
        uploader: jstr(v, &["author", "0", "name"]).or_else(|| jstr(v, &["author", "name"])),
        formats: vec![format_for(&u)],
        ..Default::default()
    }
}

/// The older pages: `var url_cache = "..."` plus `URLMediaFile = url_cache + '...'`.
fn old_player(html: &str, id: &str, page: &str) -> Option<Media> {
    let prefix = search(html, &[r#"var\s+url_cache\s*=\s*"([^"]+)";"#])?;
    let suffix = search(html, &[r"(?:URLMediaFile|urlVideo_\d+)\s*=\s*url_cache\s*\+\s*'([^']+)'"])?;
    let thumb = search(html, &[r"(?:URLMediaStill|urlFotogramaFijo_\d+)\s*=\s*url_cache\s*\+\s*'([^']+)'"]).map(|t| format!("{prefix}{t}"));
    let title = search_html(html, &[r"tituloVideo\s*=\s*'([^']+)'", r#"(?s)<h2 class="entry-header entry-title.*?>(.*?)</h2>"#, r#"<h1[^>]+class="titulo"[^>]*>([^<]+)"#])
        .or_else(|| meta(html, &["og:title"]))
        .unwrap_or_else(|| id.to_string());
    Some(Media {
        id: id.to_string(),
        title,
        extractor: "elpais".into(),
        webpage_url: page.to_string(),
        description: meta(html, &["og:description"]),
        thumbnail: thumb.or_else(|| meta(html, &["og:image"])),
        upload_date: meta(html, &["datepublished"]).as_deref().and_then(date_from_iso),
        formats: vec![format_for(&format!("{prefix}{suffix}"))],
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (page_url, want) = split_item(url);
    let id = page_id(&page_url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page, html) = http.get_text(&page_url, &[]).await?;
    let videos = ld_videos(&html);
    if videos.is_empty() {
        return old_player(&html, &id, &page).map(Extracted::Video).ok_or_else(|| ExtractError::unavailable("El País: no video in this article"));
    }
    let item_id = |i: usize| if i == 0 { id.clone() } else { format!("{id}-{}", i + 1) };
    if let Some(w) = want {
        let i = (0..videos.len()).find(|i| item_id(*i) == w).ok_or_else(|| ExtractError::unavailable(format!("El País: video {w} is not on this page")))?;
        return Ok(Extracted::Video(media_from_ld(&videos[i], w, &page)));
    }
    if videos.len() == 1 {
        let mut m = media_from_ld(&videos[0], id, &page);
        if m.description.as_deref().is_none_or(str::is_empty) {
            m.description = meta(&html, &["og:description"]);
        }
        return Ok(Extracted::Video(m));
    }
    Ok(Extracted::Playlist(Playlist {
        title: meta(&html, &["og:title"]).unwrap_or_else(|| id.clone()),
        id: id.clone(),
        extractor: "elpais".into(),
        webpage_url: page.clone(),
        uploader: None,
        entries: videos
            .iter()
            .enumerate()
            .map(|(i, v)| Entry {
                url: item_link(&page, &item_id(i)),
                id: Some(item_id(i)),
                title: jstr(v, &["name"]),
                duration: jstr(v, &["duration"]).as_deref().and_then(iso_duration),
                uploader: None,
            })
            .collect(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_durations_and_videos() {
        assert_eq!(page_id("http://elcomidista.elpais.com/elcomidista/2016/02/24/articulo/1456340311_668921.html").as_deref(), Some("1456340311_668921"));
        assert_eq!(page_id("https://elpais.com/videos/2026-12-18/el-gato-donut.html").as_deref(), Some("el-gato-donut"));
        assert!(page_id("https://elpais.com/").is_none());
        assert!(page_id("https://elpais.com/espana/").is_none());
        assert_eq!(iso_duration("P00DT00H00M42S"), Some(42.0));
        assert_eq!(iso_duration("PT1M5S"), Some(65.0));
        let h = r#"<script type="application/ld+json">{"@type":["NewsArticle"],"headline":"H","video":{"@type":"VideoObject","name":"Gato","uploadDate":"2026-12-18T17:54:13.788Z","duration":"P00DT00H00M42S","thumbnailUrl":["https://i/1.jpg"],"contentUrl":"https://vdmedia.elpais.com/x_1800.mp4","author":[{"name":"EL PAÍS"}]}}</script>"#;
        let v = ld_videos(h);
        assert_eq!(v.len(), 1);
        let m = media_from_ld(&v[0], "x".into(), "https://elpais.com/x.html");
        assert_eq!((m.title.as_str(), m.duration, m.upload_date.as_deref()), ("Gato", Some(42.0), Some("20261218")));
        assert_eq!(m.formats[0].url, "https://vdmedia.elpais.com/x_1800.mp4");
        let old = r#"var url_cache = "http://ep01.epimg.net";var URLMediaFile = url_cache + '/v/a.mp4'; tituloVideo = 'Tiempo nuevo'"#;
        let m = old_player(old, "t", "p").unwrap();
        assert_eq!((m.title.as_str(), m.formats[0].url.as_str()), ("Tiempo nuevo", "http://ep01.epimg.net/v/a.mp4"));
    }
}
