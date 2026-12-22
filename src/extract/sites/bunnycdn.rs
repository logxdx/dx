//! Bunny Stream (`iframe.mediadelivery.net/embed/<library>/<video>`, `.../play/...`, `player.mediadelivery.net`,
//! `video.bunnycdn.com`): the player page's HLS source, the original upload when the library allows it, captions and
//! the JSON-LD metadata. Many libraries only play when a Referer is sent; pages that embed a Bunny player are sent
//! here by `generic` with that page as the Referer. Links signed for one viewer (`?token=&expires=`) are kept.
//! "MediaCage" streams, which the player must keep activating while it plays, are not supported.

use crate::extract::util::{host, html_title, html_unescape, json_ld, jstr, path_parts, query_param, unsmuggle_referer, url_join};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle, Thumbnail};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

pub fn matches(url: &str) -> bool {
    ids(url).is_some()
}

/// (library id, video id).
fn ids(url: &str) -> Option<(String, String)> {
    let h = host(url);
    if !matches!(h.as_str(), "iframe.mediadelivery.net" | "player.mediadelivery.net" | "video.bunnycdn.com") {
        return None;
    }
    let p = path_parts(url);
    if !matches!(p.first().map(String::as_str), Some("embed" | "play")) {
        return None;
    }
    let lib = p.get(1).filter(|l| !l.is_empty() && l.chars().all(|c| c.is_ascii_digit()))?;
    let vid = p.get(2).filter(|v| v.len() >= 32 && v.chars().all(|c| c.is_ascii_hexdigit() || c == '-'))?;
    Some((lib.clone(), vid.clone()))
}

fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).expect("valid regex"))
}

struct Page {
    title: Option<String>,
    thumbnail: Option<String>,
    hls: Vec<String>,
    mp4: Vec<(String, Option<u32>)>,
    original: Option<String>,
    subtitles: BTreeMap<String, Vec<Subtitle>>,
    mediacage: bool,
    ld: Value,
}

fn parse_page(page_url: &str, html: &str) -> Page {
    static SOURCE: OnceLock<Regex> = OnceLock::new();
    static ATTR: OnceLock<Regex> = OnceLock::new();
    static ORIGINAL: OnceLock<Regex> = OnceLock::new();
    static VIDEO: OnceLock<Regex> = OnceLock::new();
    static TRACK: OnceLock<Regex> = OnceLock::new();
    let attr_re = re(&ATTR, r#"(?s)\b([a-z-]+)\s*=\s*(?:"([^"]*)"|'([^']*)')"#);
    let attrs = |tag: &str| -> BTreeMap<String, String> {
        attr_re
            .captures_iter(tag)
            .map(|c| (c[1].to_ascii_lowercase(), html_unescape(c.get(2).or(c.get(3)).map(|m| m.as_str()).unwrap_or(""))))
            .collect()
    };
    let mut hls = Vec::new();
    let mut mp4 = Vec::new();
    for m in re(&SOURCE, r#"(?is)<source\b[^>]*>"#).find_iter(html) {
        let a = attrs(m.as_str());
        let Some(src) = a.get("src").filter(|s| !s.is_empty()) else { continue };
        let src = url_join(page_url, src);
        let ty = a.get("type").map(|t| t.to_ascii_lowercase()).unwrap_or_default();
        if ty.contains("mpegurl") || src.contains(".m3u8") {
            hls.push(src);
        } else if ty.starts_with("video/") || src.contains(".mp4") {
            mp4.push((src, a.get("size").and_then(|s| s.parse().ok())));
        }
    }
    let mut title = None;
    let mut thumbnail = None;
    if let Some(m) = re(&VIDEO, r#"(?is)<video\b[^>]*>"#).find(html) {
        let a = attrs(m.as_str());
        title = a.get("data-plyr-config").and_then(|c| serde_json::from_str::<Value>(c).ok()).and_then(|v| jstr(&v, &["title"]));
        thumbnail = a.get("data-poster").filter(|p| p.starts_with("http")).cloned();
    }
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for m in re(&TRACK, r#"(?is)<track\b[^>]*>"#).find_iter(html) {
        let a = attrs(m.as_str());
        let Some(src) = a.get("src").filter(|s| !s.is_empty()) else { continue };
        let lang = a.get("srclang").cloned().unwrap_or_else(|| "und".into());
        subtitles.entry(lang).or_default().push(Subtitle { url: url_join(page_url, src), ext: "vtt".into(), name: a.get("label").cloned() });
    }
    let original = re(&ORIGINAL, r#"(?:var|const|let)\s+originalUrl\s*=\s*["']([^"']+)["']"#)
        .captures(html)
        .map(|c| c[1].to_string())
        .filter(|u| u.starts_with("http"));
    let ld = json_ld(html).into_iter().find(|i| i.get("@type").map(|t| t.to_string()).unwrap_or_default().contains("VideoObject")).unwrap_or(Value::Null);
    Page { title, thumbnail, hls, mp4, original, subtitles, mediacage: html.contains("/activate'") || html.contains("/activate\""), ld }
}

/// The first link line after a `marker` tag line of a playlist.
fn first_line_after<'a>(text: &'a str, marker: &str) -> Option<&'a str> {
    let mut lines = text.lines().map(str::trim);
    lines.find(|l| l.starts_with(marker))?;
    lines.find(|l| !l.is_empty() && !l.starts_with('#'))
}

/// The AES-128 key link of a media playlist, if its segments are encrypted.
fn key_uri(media_playlist: &str) -> Option<String> {
    static KEY: OnceLock<Regex> = OnceLock::new();
    re(&KEY, r#"#EXT-X-KEY:[^\n]*METHOD=AES-128[^\n]*URI="([^"]+)""#).captures(media_playlist).map(|c| c[1].to_string())
}

/// Whether the stream's AES key is withheld from a plain request (Bunny's MediaCage protection, which hands the key
/// only to a player that keeps activating its session).
async fn key_withheld(http: &Http, master: &str, referer: &str) -> bool {
    let h = [("Referer", referer)];
    let Ok((master_url, text)) = http.get_text(master, &h).await else { return false };
    let Some(variant) = first_line_after(&text, "#EXT-X-STREAM-INF") else { return false };
    let variant_url = url_join(&master_url, variant);
    let Ok((_, media)) = http.get_text(&variant_url, &h).await else { return false };
    let Some(key) = key_uri(&media) else { return false };
    http.probe(&url_join(&variant_url, &key), &h).await.is_err_and(|e| e.code == "HTTP_FORBIDDEN")
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (url, embedder) = unsmuggle_referer(url);
    let (lib, vid) = ids(&url).ok_or_else(|| ExtractError::unsupported(&url))?;
    let mut page_url = format!("https://iframe.mediadelivery.net/embed/{lib}/{vid}");
    let signed: Vec<String> = ["token", "expires"]
        .iter()
        .filter_map(|k| query_param(&url, k).map(|v| format!("{k}={}", crate::extract::util::enc(&v))))
        .collect();
    if !signed.is_empty() {
        page_url += &format!("?{}", signed.join("&"));
    }
    let referer = embedder.unwrap_or_else(|| "https://iframe.mediadelivery.net/".into());
    let (_, html) = http.get_text(&page_url, &[("Referer", &referer)]).await?;
    match html_title(&html).map(|t| t.trim().to_string()).as_deref() {
        Some("403") => {
            return Err(ExtractError::login(
                "Bunny Stream: this video only plays on the site that embeds it (pass that page's link, or --referer)",
            ))
        }
        Some("404") => return Err(ExtractError::unavailable("Bunny Stream: no such video")),
        _ => {}
    }
    let p = parse_page(&page_url, &html);
    if let Some(master) = p.hls.first() {
        if key_withheld(http, master, &page_url).await {
            return Err(ExtractError::drm("Bunny Stream (MediaCage)"));
        }
    }
    let mut formats = Vec::new();
    for (i, u) in p.hls.iter().enumerate() {
        formats.push(Format::hls(&if i == 0 { "hls".to_string() } else { format!("hls-{i}") }, u));
    }
    for (u, h) in &p.mp4 {
        let mut f = Format::http(&format!("mp4-{}", h.map(|h| format!("{h}p")).unwrap_or_else(|| formats.len().to_string())), u, "mp4");
        f.height = *h;
        formats.push(f);
    }
    if let Some(orig) = &p.original {
        // The library decides whether its originals are reachable: keep it only if it answers.
        if let Ok((_, ctype, size)) = http.probe(orig, &[("Referer", &page_url)]).await {
            let ext = ctype.as_deref().and_then(crate::extract::util::mime_ext).filter(|e| *e != "m3u8").unwrap_or("mp4");
            let mut f = Format::http("source", orig, ext);
            f.filesize = size;
            f.preference = Some(1);
            formats.push(f);
        }
    }
    if formats.is_empty() {
        return Err(if p.mediacage {
            ExtractError::new("UNSUPPORTED_URL", "Bunny Stream: this library uses MediaCage streams, which dx doesn't download")
        } else {
            ExtractError::unavailable("Bunny Stream: the player has no playable source for this video")
        });
    }
    let formats = formats.into_iter().map(|f| f.header("Referer", &page_url)).collect();
    let ts = jstr(&p.ld, &["uploadDate"]).and_then(|d| crate::extract::util::unix_from_iso(&d));
    let thumb = p.thumbnail.or_else(|| jstr(&p.ld, &["thumbnailUrl"]));
    let mut headers = BTreeMap::new();
    headers.insert("Referer".to_string(), page_url.clone());
    Ok(Extracted::Video(Media {
        id: vid.clone(),
        title: p.title.or_else(|| jstr(&p.ld, &["name"])).unwrap_or_else(|| vid.clone()),
        extractor: "bunnycdn".into(),
        webpage_url: format!("https://iframe.mediadelivery.net/embed/{lib}/{vid}"),
        description: jstr(&p.ld, &["description"]).filter(|d| !d.trim().is_empty()),
        duration: jstr(&p.ld, &["duration"]).and_then(|d| crate::extract::util::parse_duration(&d)),
        timestamp: ts,
        upload_date: ts.map(crate::extract::util::date_from_unix),
        thumbnail: thumb.clone(),
        thumbnails: thumb.map(|url| vec![Thumbnail { url, width: None, height: None }]).unwrap_or_default(),
        formats,
        subtitles: p.subtitles,
        http_headers: headers,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_player_page() {
        let v = "e73edec1-e381-4c8b-ae73-717a140e0924";
        assert_eq!(ids(&format!("https://iframe.mediadelivery.net/embed/113933/{v}?autoplay=true")), Some(("113933".into(), v.into())));
        assert_eq!(ids(&format!("https://iframe.mediadelivery.net/play/113933/{v}")), Some(("113933".into(), v.into())));
        assert_eq!(ids(&format!("https://player.mediadelivery.net/embed/519128/{v}")), Some(("519128".into(), v.into())));
        assert_eq!(ids("https://iframe.mediadelivery.net/embed/113933/"), None);
        assert_eq!(ids("https://bunny.net/stream/"), None);
        let html = r#"<script type="application/ld+json">{"@context":"https://schema.org","@type":"VideoObject","name":"clip.mp4",
            "description":"","thumbnailUrl":"https://vz-1.b-cdn.net/x/thumbnail.jpg","uploadDate":"2023-08-28T19:41:13.5580000+00:00","duration":"PT7S"}</script>
            <video id="main-video" data-plyr-config='{ "title": "mistress morgana (3).mp4" }' data-poster="https://vz-1.b-cdn.net/x/thumbnail.jpg">
            <source type="application/vnd.apple.mpegURL" src="https://vz-1.b-cdn.net/x/playlist.m3u8">
            <track kind="captions" label="English" srclang="en" src="https://vz-1.b-cdn.net/x/captions/EN.vtt"></video>
            <script>var originalUrl = 'https://vz-1.b-cdn.net/x/original';</script>"#;
        let p = parse_page("https://iframe.mediadelivery.net/embed/1/x", html);
        assert_eq!(p.title.as_deref(), Some("mistress morgana (3).mp4"));
        assert_eq!(p.hls, vec!["https://vz-1.b-cdn.net/x/playlist.m3u8"]);
        assert_eq!(p.original.as_deref(), Some("https://vz-1.b-cdn.net/x/original"));
        assert_eq!(p.subtitles["en"][0].url, "https://vz-1.b-cdn.net/x/captions/EN.vtt");
        assert_eq!(jstr(&p.ld, &["duration"]).as_deref(), Some("PT7S"));
        assert!(!p.mediacage);
        let master = "#EXTM3U\n#EXT-X-VERSION:3\n\n#EXT-X-STREAM-INF:BANDWIDTH=2361860,RESOLUTION=854x480\n480p/video.m3u8\n";
        assert_eq!(first_line_after(master, "#EXT-X-STREAM-INF"), Some("480p/video.m3u8"));
        let media = "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"/2e85/key/0d6c\"\n#EXTINF:4.0,\nvideo0.dts\n";
        assert_eq!(key_uri(media).as_deref(), Some("/2e85/key/0d6c"));
        assert_eq!(key_uri("#EXTM3U\n#EXTINF:4.0,\nv0.ts\n"), None);
    }
}
