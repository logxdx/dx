//! puhutv (Turkey). PuhuTV: an episode, film or trailer (`puhutv.com/<slug>-izle`): the page's Next.js data
//! (`movieAssets`, or yt-dlp's older `api/slug/<slug>-izle` record) gives the asset id, and `api/assets/<id>/videos`
//! the streams (an HLS master, or MP4 / HLS renditions). PuhuTVSerie: a show (`puhutv.com/<slug>-detay`): its
//! episodes as a playlist (a film's detail page points to the film itself). Many streams play only in Turkey: the
//! API's 403 answers GEO_BLOCKED.

use super::common::{jstring, next_data};
use crate::extract::util::{date_from_unix, path_parts, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;

#[derive(Debug, PartialEq)]
enum Kind {
    Video(String),
    Serie(String),
}

fn kind(url: &str) -> Option<Kind> {
    let u = url::Url::parse(url).ok()?;
    if !matches!(u.host_str()?, "puhutv.com" | "www.puhutv.com") {
        return None;
    }
    let p = path_parts(url);
    let first = p.first()?;
    if let Some(s) = first.strip_suffix("-izle").filter(|s| !s.is_empty()) {
        return Some(Kind::Video(s.to_string()));
    }
    first.strip_suffix("-detay").filter(|s| !s.is_empty()).map(|s| Kind::Serie(s.to_string()))
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// Formats of an `api/assets/<id>/videos` answer.
fn formats(d: &Value) -> Vec<Format> {
    let mut seen: Vec<String> = Vec::new();
    let mut out = Vec::new();
    for v in d["data"]["videos"].as_array().into_iter().flatten() {
        let Some(u) = v["url"].as_str().filter(|u| u.starts_with("http")) else { continue };
        if seen.iter().any(|s| s == u) {
            continue;
        }
        seen.push(u.to_string());
        let playlist = v["is_playlist"].as_bool();
        if (v["stream_type"].as_str() == Some("hls") && playlist == Some(true)) || u.contains("playlist.m3u8") {
            out.push(Format::hls(&format!("hls-{}", out.len()), u));
            continue;
        }
        let q = v["quality"].as_u64().map(|q| q as u32);
        let fmt = v["video_format"].as_str();
        let is_hls = (fmt == Some("hls") || u.contains("/hls/") || u.contains("/chunklist.m3u8")) && playlist == Some(false);
        let mut f = if is_hls {
            Format::hls(&q.map(|q| format!("hls-{q}p")).unwrap_or_else(|| "hls".into()), u)
        } else if fmt == Some("mp4") {
            Format::http(&q.map(|q| format!("http-{q}p")).unwrap_or_else(|| "http".into()), u, "mp4")
        } else {
            continue;
        };
        f.height = q;
        out.push(f);
    }
    out
}

/// The asset record of an `-izle` page: (asset id, show title, display name, description, season, episode).
fn asset_of(html: &str) -> Option<Value> {
    let nd = next_data(html)?;
    let a = &nd["props"]["pageProps"]["movieAssets"]["data"];
    a.is_object().then(|| a.clone())
}

async fn video(http: &Http, url: &str, slug: &str) -> Result<Extracted> {
    let page = format!("https://puhutv.com/{slug}-izle");
    let html = http.get_text(&page, &[]).await.map(|(_, b)| b).unwrap_or_default();
    let asset = match asset_of(&html) {
        Some(a) => a,
        None => {
            let d = http.get_json(&format!("https://puhutv.com/api/slug/{slug}-izle"), &[]).await?;
            let a = d["data"].clone();
            if a["id"].is_null() || a.get("titles").is_some() {
                return Err(ExtractError::unavailable(format!("puhutv: no video {slug}")));
            }
            a
        }
    };
    let id = jstring(&asset["id"]).ok_or_else(|| ExtractError::parse("puhutv: asset without an id"))?;
    let (status, videos) = http.get_json_status(&format!("https://puhutv.com/api/assets/{id}/videos"), &[]).await?;
    if status == 403 {
        return Err(ExtractError::new("GEO_BLOCKED", "puhutv: this video plays only in Turkey (try --proxy)"));
    }
    if status >= 400 {
        return Err(ExtractError::new("HTTP_STATUS", format!("puhutv: the video API answered {status}")));
    }
    let formats = formats(&videos);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("puhutv: no stream for this video"));
    }
    // Title: the show's name and the episode's display name (yt-dlp's `name` + `display_name`).
    let show = asset["title"].as_str().or(asset["title"]["name"].as_str()).or(asset["name"].as_str());
    let display = asset["display_name"].as_str().filter(|d| !d.is_empty());
    let title = match (show, display) {
        (Some(s), Some(d)) if !d.contains(s) => format!("{s} {d}"),
        (_, Some(d)) => d.to_string(),
        (Some(s), None) => s.to_string(),
        (None, None) => slug.to_string(),
    };
    // A trailer's asset has no display name; the videos record names it in full.
    let title = match videos["data"]["display_name"].as_str().filter(|d| display.is_none() && d.len() > title.len() && d.starts_with(&title)) {
        Some(full) => full.to_string(),
        None => title,
    };
    let meta = &asset["meta"];
    let ts = asset["created_at"].as_str().and_then(unix_from_iso);
    let dur = meta["duration"].as_f64().map(|m| (m * 60.0).round()).or_else(|| asset["content"]["duration_in_ms"].as_f64().map(|ms| ms / 1000.0));
    Ok(Extracted::Video(Media {
        id,
        title,
        extractor: "puhutv".into(),
        webpage_url: url.to_string(),
        description: meta["description"].as_str().or(asset["description"].as_str()).map(str::to_string),
        thumbnail: asset["image"].as_str().map(str::to_string),
        duration: dur,
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        tags: meta["groups"].as_array().into_iter().flatten().filter_map(|g| g["name"].as_str().map(str::to_string)).collect(),
        formats,
        ..Default::default()
    }))
}

/// The episode slugs of a `-detay` page's data, and the show's name; or a film's own `-izle` slug.
fn serie_entries(nd: &Value) -> (Vec<(String, Option<String>)>, Option<String>, Option<String>) {
    let pp = &nd["props"]["pageProps"];
    let details = &pp["details"]["data"];
    let name = details["name"].as_str().map(str::to_string);
    let mut out: Vec<(String, Option<String>)> = pp["allEpisodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| Some((e["slug"].as_str()?.to_string(), e["title"].as_str().map(str::to_string))))
        .collect();
    if out.is_empty() {
        out = pp["episodeData"]["data"]["episodes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|e| Some((e["slug"].as_str()?.to_string(), e["name"].as_str().map(str::to_string))))
            .collect();
    }
    let film = details["to_watch_asset_slug"].as_str().map(str::to_string);
    (out, name, film)
}

async fn serie(http: &Http, url: &str, slug: &str) -> Result<Extracted> {
    let (_, html) = http.get_text(&format!("https://puhutv.com/{slug}-detay"), &[]).await?;
    let nd = next_data(&html).ok_or_else(|| ExtractError::unavailable(format!("puhutv: no show {slug}")))?;
    let (eps, name, film) = serie_entries(&nd);
    if eps.is_empty() {
        if let Some(f) = film {
            let f = if f.ends_with("-izle") { f } else { format!("{f}-izle") };
            return Ok(Extracted::Url { url: format!("https://puhutv.com/{f}") });
        }
        return Err(ExtractError::unavailable(format!("puhutv: {slug} lists no episodes")));
    }
    let entries = eps
        .into_iter()
        .map(|(s, t)| {
            let s = if s.ends_with("-izle") { s } else { format!("{s}-izle") };
            Entry { url: format!("https://puhutv.com/{s}"), title: t, ..Default::default() }
        })
        .collect();
    Ok(Extracted::Playlist(Playlist {
        id: slug.to_string(),
        title: name.unwrap_or_else(|| slug.to_string()),
        extractor: "puhutv:serie".into(),
        webpage_url: url.to_string(),
        entries,
        ..Default::default()
    }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Video(s) => video(http, url, &s).await,
        Kind::Serie(s) => serie(http, url, &s).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links() {
        assert_eq!(kind("https://puhutv.com/bi-kucuk-eylul-meselesi-izle"), Some(Kind::Video("bi-kucuk-eylul-meselesi".into())));
        assert_eq!(kind("https://puhutv.com/jet-sosyete-1-bolum-izle"), Some(Kind::Video("jet-sosyete-1-bolum".into())));
        assert_eq!(kind("https://puhutv.com/deniz-yildizi-detay"), Some(Kind::Serie("deniz-yildizi".into())));
        assert!(!matches("https://puhutv.com/"));
        assert!(!matches("https://puhutv.com/diziler"));
    }

    #[test]
    fn records() {
        let v = json!({"data": {"videos": [
            {"url": "https://p/1080p.smil/playlist.m3u8?st=x", "stream_type": "pseudo", "is_playlist": false, "video_format": "mp4", "quality": 144},
            {"url": "https://p/1080p.smil/playlist.m3u8?st=x", "quality": 240},
            {"url": "https://p/a_720.mp4", "video_format": "mp4", "is_playlist": false, "quality": 720},
            {"url": "https://p/hls/chunklist.m3u8", "video_format": "hls", "is_playlist": false, "quality": 480}]}});
        let f = formats(&v);
        assert_eq!(f.len(), 3);
        assert_eq!(f[0].url, "https://p/1080p.smil/playlist.m3u8?st=x");
        assert_eq!((f[1].format_id.as_str(), f[1].height), ("http-720p", Some(720)));
        assert_eq!(f[2].format_id, "hls-480p");
        let nd = json!({"props": {"pageProps": {"details": {"data": {"name": "Çin Hedefleri"}},
            "allEpisodes": [{"title": "Çin Hedefleri 1. Sezon 1. Bölüm", "slug": "cin-hedefleri-1-sezon-1-bolum-izle"}]}}});
        let (eps, name, film) = serie_entries(&nd);
        assert_eq!(eps[0].0, "cin-hedefleri-1-sezon-1-bolum-izle");
        assert_eq!(name.as_deref(), Some("Çin Hedefleri"));
        assert!(film.is_none());
        let html = r#"<script id="__NEXT_DATA__" type="application/json">{"props":{"pageProps":{"movieAssets":{"data":{"id":34623,"title":"Çin Hedefleri","display_name":"1. Sezon 1. Bölüm"}}}}}</script>"#;
        assert_eq!(asset_of(html).unwrap()["id"], 34623);
    }
}
