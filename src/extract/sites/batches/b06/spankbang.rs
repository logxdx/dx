//! SpankBang (`spankbang.com/<id>/video/<slug>`, `/<id>/play`, `/<id>/embed`, a video inside a playlist
//! `/<pl>-<id>/playlist/<slug>`, the `m.` and language subdomains) and its playlists (`/<id>/playlist/<slug>`), as
//! yt-dlp's SpankBang extractors: the page's `stream_url_<quality>` variables (or the `api/videos/stream` answer
//! for its stream key) list the files. The site sits behind Cloudflare's bot check, which dx doesn't solve.

use super::common::{clean_html, fetch, ld_video, media, merge_ld, rx, search, search_clean, str_to_int, unescape};
use crate::extract::util::{meta, parse_duration, url_ext, url_join};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Playlist, Result};

#[derive(Debug, PartialEq)]
enum Kind {
    Video(String),
    /// (id, slug)
    Playlist(String, String),
}

fn kind(url: &str) -> Option<Kind> {
    if let Some(c) = rx(r"^https?://(?:[^/]+\.)?spankbang\.com/(?:([\da-z]+)/(?:video|play|embed)\b|[\da-z]+-([\da-z]+)/playlist/[^/?#&]+)").captures(url) {
        return c.get(1).or(c.get(2)).map(|m| Kind::Video(m.as_str().to_string()));
    }
    let c = rx(r"^https?://(?:[^/]+\.)?spankbang\.com/([\da-z]+)/playlist/([^/?#]+)").captures(url)?;
    Some(Kind::Playlist(c[1].to_string(), c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// Height from a format name: `720p`, `4k`, `1920x1080`.
fn resolution(id: &str) -> (Option<u32>, Option<u32>) {
    if let Some(c) = rx(r"(\d+)[xX](\d+)").captures(id) {
        return (c[1].parse().ok(), c[2].parse().ok());
    }
    if let Some(h) = search(id, &[r"(?i)(\d+)p"]) {
        return (None, h.parse().ok());
    }
    match search(id, &[r"(?i)\b([48])k\b"]).as_deref() {
        Some("4") => (None, Some(2160)),
        Some("8") => (None, Some(4320)),
        _ => (None, None),
    }
}

fn add_format(formats: &mut Vec<Format>, id: &str, u: &str) {
    if !u.starts_with("http") {
        return;
    }
    let ext = url_ext(u).unwrap_or_default();
    if id.starts_with("m3u8") || ext == "m3u8" {
        formats.push(Format::hls("hls", u));
    } else if id.starts_with("mpd") || ext == "mpd" {
        formats.push(Format::dash("dash", u));
    } else {
        let (w, h) = resolution(id);
        if ext == "mp4" || w.is_some() || h.is_some() {
            let mut f = Format::http(id, u, "mp4");
            f.width = w;
            f.height = h;
            formats.push(f);
        }
    }
}

async fn video(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let page_url = url.replace(&format!("/{id}/embed"), &format!("/{id}/video"));
    let (final_url, page) = fetch(http, "SpankBang", &page_url, &[]).await?;
    if rx(r#"<[^>]+\b(?:id|class)=["']video_removed"#).is_match(&page) {
        return Err(ExtractError::unavailable(format!("SpankBang: video {id} is not available")));
    }
    let mut formats = Vec::new();
    for c in rx(r#"stream_url_([^\s=]+)\s*=\s*["']([^"']+)["']"#).captures_iter(&page) {
        add_format(&mut formats, &c[1], &c[2]);
    }
    if formats.is_empty() {
        let key = search(&page, &[r#"data-streamkey\s*=\s*["']([^"']+)["']"#]).ok_or_else(|| ExtractError::parse("SpankBang: no stream key"))?;
        let body = http
            .post_form(
                "https://spankbang.com/api/videos/stream",
                &[("id", key.as_str()), ("data", "0")],
                &[("Referer", url), ("X-Requested-With", "XMLHttpRequest")],
            )
            .await?;
        let stream: serde_json::Value = serde_json::from_str(&body).map_err(|e| ExtractError::parse(format!("SpankBang: stream answer ({e})")))?;
        for (k, v) in stream.as_object().into_iter().flatten() {
            let u = v.as_str().or_else(|| v[0].as_str());
            if let Some(u) = u {
                add_format(&mut formats, k, u);
            }
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("SpankBang: the video has no files"));
    }
    let title = search_clean(&page, &[r#"(?s)<h1[^>]+\btitle=["']([^"']+)["']>"#]).unwrap_or_else(|| id.to_string());
    let mut m = media("spankbang", id, &title, &final_url);
    m.description = search(&page, &[r#"<div[^>]+\bclass=["']bottom[^>]+>\s*<p>[^<]*</p>\s*<p>([^<]+)"#]).map(|d| unescape(&d));
    m.thumbnail = meta(&page, &["og:image"]);
    m.uploader = search_clean(&page, &[r#"(?s)<svg[^>]+\bclass="(?:[^"]*?user[^"]*?)">.*?</svg>([^<]+)"#]);
    m.uploader_id = search(&page, &[r#"<a[^>]+href="/profile/([^"]+)""#]);
    m.duration = search(&page, &[r#"<div[^>]+\bclass=["']right_side[^>]+>\s*<span>([^<]+)"#]).and_then(|d| parse_duration(&d));
    m.view_count = search(&page, &[r"([\d,.]+)\s+plays"]).and_then(|v| str_to_int(&v));
    if let Some(ld) = ld_video(&page) {
        merge_ld(&mut m, &ld);
    }
    m.formats = formats;
    Ok(Extracted::Video(m))
}

async fn playlist(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let (final_url, page) = fetch(http, "SpankBang", url, &[]).await?;
    let mut entries: Vec<Entry> = Vec::new();
    for c in rx(r#"<a[^>]+\bhref=["'](/?[\da-z]+-([\da-z]+)/playlist/[^"'][^"']*)["']"#).captures_iter(&page) {
        let vid = c[2].to_string();
        if entries.iter().any(|e| e.id.as_deref() == Some(&vid)) {
            continue;
        }
        entries.push(Entry { url: url_join(&final_url, &c[1]), id: Some(vid), ..Default::default() });
    }
    let title = search(&page, &[r#"(?s)<h1[^>]+data-testid=["']playlist-title["'][^>]*>(.+?)</h1>"#])
        .map(|t| clean_html(&t).trim_end_matches(" Playlist").to_string())
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| id.to_string());
    Ok(Extracted::Playlist(Playlist {
        id: id.to_string(),
        title,
        extractor: "spankbang".into(),
        webpage_url: url.to_string(),
        entries,
        ..Default::default()
    }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Video(id) => video(http, url, &id).await,
        Kind::Playlist(id, _) => playlist(http, url, &id).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds() {
        for (u, id) in [
            ("https://spankbang.com/56b3d/video/the+slut+maker+hmv", "56b3d"),
            ("http://m.spankbang.com/1o2de/video/can+t+remember+her+name", "1o2de"),
            ("https://m.spankbang.com/3vvn/play/fantasy+solo/480p/", "3vvn"),
            ("https://m.spankbang.com/3vvn/play", "3vvn"),
            ("https://spankbang.com/2y3td/embed/", "2y3td"),
            ("https://spankbang.com/2v7ik-7ecbgu/playlist/latina+booty", "7ecbgu"),
        ] {
            assert_eq!(kind(u), Some(Kind::Video(id.into())), "{u}");
        }
        assert_eq!(kind("https://spankbang.com/ug0k/playlist/big+ass+titties"), Some(Kind::Playlist("ug0k".into(), "big+ass+titties".into())));
        assert!(kind("https://spankbang.com/s/foo/").is_none());
    }

    #[test]
    fn formats() {
        let mut f = Vec::new();
        add_format(&mut f, "720p", "https://x/a.mp4");
        add_format(&mut f, "4k", "https://x/b.mp4");
        add_format(&mut f, "m3u8", "https://x/c.m3u8");
        add_format(&mut f, "thumb", "https://x/c.jpg");
        assert_eq!(f.len(), 3);
        assert_eq!(f[0].height, Some(720));
        assert_eq!(f[1].height, Some(2160));
        assert_eq!(resolution("1920x1080"), (Some(1920), Some(1080)));
    }
}
