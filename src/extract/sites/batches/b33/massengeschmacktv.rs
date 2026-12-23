//! Massengeschmack TV (`massengeschmack.tv/play/<episode>`), which now redirects to its successor Orangeflix
//! (`orangeflix.de/clip/<episode>`). yt-dlp reads the old page's `MEDIA = [...]` sources and download links; the new
//! Next.js page carries the clip (title, description, picture, duration and its download files on
//! massengeschmack.tv) in its flight data. dx reads either.

use super::common::{cap, js_to_json, next_flight};
use crate::extract::util::{html_unescape, jnum, jstr, json_after, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

fn episode(url: &str) -> Option<String> {
    cap(r"^https?://(?:www\.)?massengeschmack\.tv/play/([^?&#]+)", url, "")
}

pub fn matches(url: &str) -> bool {
    episode(url).is_some()
}

/// `1,44 GiB` / `546 MiB` in bytes.
fn parse_size(s: &str) -> Option<u64> {
    let c = crate::extract::util::regex_cached(r"([\d.,]+)\s*([GMK])iB").ok()?.captures(s)?;
    let n: f64 = c[1].replace('.', "").replace(',', ".").parse().ok()?;
    let mul = match &c[2] {
        "G" => 1024f64.powi(3),
        "M" => 1024f64.powi(2),
        _ => 1024.0,
    };
    Some((n * mul) as u64)
}

/// The old page: `MEDIA = [...]` sources, then the download links.
fn old_formats(html: &str) -> Vec<Format> {
    let mut out = Vec::new();
    if let Some(sources) = cap(r"(?s)MEDIA\s*=\s*(\[.+?\]);", html, "").and_then(|s| serde_json::from_str::<Value>(&js_to_json(&s)).ok()) {
        for s in sources.as_array().into_iter().flatten() {
            let Some(src) = jstr(s, &["src"]) else { continue };
            let src = crate::extract::util::abs_url(&src);
            match url_ext(&src).as_deref() {
                Some("m3u8") => out.push(Format::hls("hls", &src)),
                e => out.push(Format::http(e.unwrap_or("mp4"), &src, e.unwrap_or("mp4"))),
            }
        }
    }
    let re = crate::extract::util::regex_cached(r#"(?s)<a[^>]+?href="((?:https:)?//[^"]+)".*?<strong>(.+?)</strong>.*?<small>(?:(\d+)x(\d+))?\s+?\(([\d,]+\s*[GM]iB)\)</small>"#);
    for c in re.iter().flat_map(|r| r.captures_iter(html)) {
        let id = html_unescape(&c[2]);
        let u = crate::extract::util::abs_url(&c[1]);
        let mut f = Format::http(&id, &u, &url_ext(&u).unwrap_or_else(|| "mp4".into()));
        f.width = c.get(3).and_then(|m| m.as_str().parse().ok());
        f.height = c.get(4).and_then(|m| m.as_str().parse().ok());
        f.filesize = parse_size(&c[5]);
        if id.starts_with("Audio") {
            f.vcodec = Some("none".into());
        }
        out.push(f);
    }
    out
}

/// The Orangeflix clip's download files.
fn clip_formats(clip: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    for d in clip["downloads"].as_array().into_iter().flatten() {
        let Some(u) = jstr(d, &["url"]).filter(|u| u.starts_with("http")) else { continue };
        let ext = url_ext(&u).unwrap_or_else(|| "mp4".into());
        let id = jstr(d, &["desc"]).unwrap_or_else(|| ext.clone());
        let mut f = Format::http(&id, &u, &ext);
        f.filesize = jnum(d, &["size"]).map(|s| s as u64);
        if let Some((w, h)) = jstr(d, &["dimensions"]).and_then(|s| s.split_once('x').map(|(w, h)| (w.parse().ok(), h.parse().ok()))) {
            f.width = w;
            f.height = h;
        }
        if d["t"] == "music" {
            f = f.audio_only(&ext);
        }
        out.push(f);
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let ep = episode(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (final_url, html) = http.get_text(url, &[]).await?;
    let flight = next_flight(&html);
    if let Some(clip) = json_after(&flight, "\"clip\":").filter(|c| c["downloads"].is_array() || c["id"].is_string()) {
        let formats = clip_formats(&clip);
        if formats.is_empty() {
            return Err(ExtractError::login("Massengeschmack: this episode is for subscribers (pass --cookies from a signed-in browser session)"));
        }
        let title = match (jstr(&clip, &["projectTitle"]), jstr(&clip, &["title"])) {
            (Some(p), Some(t)) => format!("{p} – {t}"),
            (p, t) => t.or(p).unwrap_or(ep.clone()),
        };
        return Ok(Extracted::Video(Media {
            id: jstr(&clip, &["id"]).unwrap_or(ep),
            title,
            extractor: "massengeschmack.tv".into(),
            webpage_url: final_url,
            description: jstr(&clip, &["description"]),
            thumbnail: jstr(&clip, &["image"]),
            duration: jnum(&clip, &["durationSeconds"]),
            timestamp: clip["time"].as_i64(),
            upload_date: clip["time"].as_i64().map(crate::extract::util::date_from_unix),
            formats,
            ..Default::default()
        }));
    }
    let formats = old_formats(&html);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Massengeschmack: no media on this page"));
    }
    Ok(Extracted::Video(Media {
        id: ep.clone(),
        title: cap(r#"<span[^>]+\bid=["']clip-title["'][^>]*>([^<]+)"#, &html, "").map(|t| html_unescape(t.trim())).unwrap_or(ep),
        extractor: "massengeschmack.tv".into(),
        webpage_url: url.to_string(),
        thumbnail: cap(r#"POSTER\s*=\s*"([^"]+)"#, &html, ""),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls() {
        assert_eq!(episode("https://massengeschmack.tv/play/fktv202").as_deref(), Some("fktv202"));
        assert!(!matches("https://massengeschmack.tv/mag/fktv"));
    }

    #[test]
    fn sizes_and_formats() {
        assert_eq!(parse_size("1,44 GiB"), Some((1.44 * 1024f64.powi(3)) as u64));
        assert_eq!(parse_size("546 MiB"), Some(546 * 1024 * 1024));
        let c = json!({"downloads": [
            {"size": 572413594, "dimensions": "1280x720", "desc": "HD 720p", "url": "https://massengeschmack.tv/dl/fktv202/UNREG-fktv/fktv202HD.mp4", "t": "film"},
            {"size": 55059526, "desc": "Audio mp3", "url": "https://massengeschmack.tv/dl/fktv202/UNREG-audio/fktv202.mp3", "t": "music"}]});
        let f = clip_formats(&c);
        assert_eq!(f.len(), 2);
        assert_eq!(f[0].height, Some(720));
        assert!(f[1].is_audio_only());
        let old = r#"<script>var MEDIA = [{src: "//cdn.massengeschmack.tv/a.m3u8", type: "application/x-mpegURL"}];</script>
<a href="https://dl.massengeschmack.tv/a.mp4"><strong>HD 720p</strong> <small>1280x720 (546 MiB)</small></a>"#;
        let f = old_formats(old);
        assert_eq!(f.len(), 2);
        assert_eq!(f[1].format_id, "HD 720p");
        assert_eq!(f[1].width, Some(1280));
    }
}
