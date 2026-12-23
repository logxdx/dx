//! Vevo: videos by ISRC (`vevo.com/watch/[<artist>/<title>/]<isrc>`, `embed.vevo.com/?isrc=<isrc>`,
//! `cache.vevo.com/m/html/embed.html?video=`, `videoplayer.vevo.com/embed/embedded?videoId=`,
//! `tv.vevo.com/watch/artist/<a>/<isrc>`, `vevo:<isrc>`) and genre/playlist pages (`vevo.com/watch/genre/<g>`,
//! `/watch/playlist/<id>`).
//!
//! A video is read as yt-dlp reads it, from the legacy API (`apiv2.vevo.com`, with an anonymous token from
//! `accounts.vevo.com`): its stream list holds HLS, DASH and MP4 versions. When that API is down, the embed player's
//! GraphQL API (`api.vevo.com/graphql`, with the player's public bearer and the embed's `partnerId`) is asked
//! instead; it answers `unavailable` for videos the partner can't show. Since 2025 vevo.com's own pages redirect to
//! a corporate site, so the page fallbacks (the `__INITIAL_STORE__` of a watch or genre page) rarely apply.

use super::common::re;
use crate::extract::util::{jnum, jstr, query_param, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::{json, Value};
use std::sync::OnceLock;

const CLIENT_ID: &str = "SPupX1tvqFEopQ1YS6SS";
/// The embed player's public GraphQL bearer (in its script).
const EMBED_BEARER: &str = "s4nageca7jx3b76zxgnn1dzya8";
const SYN_QUERY: &str = "query watchQuery($isrc: String!, $partnerId: String!) { synVideo(id: $isrc, synId: $partnerId) { id title \
thumbnail hls label mp4 { quality url } copyright duration unavailable artists { role artist { id name } } } }";

fn video_id(url: &str) -> Option<String> {
    static WATCH: OnceLock<regex::Regex> = OnceLock::new();
    static OTHER: OnceLock<regex::Regex> = OnceLock::new();
    if let Some(c) = re(&WATCH, r"^https?://(?:www\.)?vevo\.com/watch/(?:[^/]+/(?:[^/]+/)?)?([^&?#/]+)").captures(url) {
        let after = url.split_once("/watch/").map(|(_, r)| r).unwrap_or("");
        return (!after.starts_with("playlist") && !after.starts_with("genre")).then(|| c[1].to_string());
    }
    re(
        &OTHER,
        r"^(?:https?://cache\.vevo\.com/m/html/embed\.html\?video=|https?://videoplayer\.vevo\.com/embed/embedded\?videoId=|https?://embed\.vevo\.com/.*?[?&]isrc=|https?://tv\.vevo\.com/watch/artist/[^/]+/|vevo:)([^&?#]+)",
    )
    .captures(url)
    .map(|c| c[1].to_string())
}

fn playlist_parts(url: &str) -> Option<(String, String)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?vevo\.com/watch/(playlist|genre)/([^/?#&]+)").captures(url).map(|c| (c[1].to_string(), c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    playlist_parts(url).is_some() || video_id(url).is_some()
}

/// The `window.__INITIAL_STORE__` of a vevo.com page.
fn initial_store(html: &str) -> Option<Value> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    serde_json::from_str(&re(&RE, r"(?s)window\.__INITIAL_STORE__\s*=\s*(\{.+?\});\s*</script>").captures(html)?[1]).ok()
}

/// (version name, CDN) of a stream version number.
fn version_name(v: Option<u64>) -> &'static str {
    match v {
        Some(0) => "youtube",
        Some(1) | Some(3) => "level3",
        Some(2) => "akamai",
        Some(4) => "amazon",
        _ => "generic",
    }
}

/// An MP4 version's link: `_<quality>_<w>x<h>_<vcodec>_<vbr>_<acodec>_<abr>.<ext>`.
fn mp4_format(id_prefix: &str, quality: Option<&str>, u: &str) -> Option<Format> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"(?i)_([a-z0-9]+)_([0-9]+)x([0-9]+)_([a-z0-9]+)_([0-9]+)_([a-z0-9]+)_([0-9]+)\.([a-z0-9]+)").captures(u)?;
    let mut f = Format::http(&format!("{id_prefix}-{}", quality.unwrap_or(&c[1])), u, &c[8].to_ascii_lowercase());
    f.width = c[2].parse().ok();
    f.height = c[3].parse().ok();
    f.vcodec = Some(c[4].to_string());
    f.acodec = Some(c[6].to_string());
    let (vbr, abr): (f64, f64) = (c[5].parse().unwrap_or(0.0), c[7].parse().unwrap_or(0.0));
    f.tbr = Some(vbr + abr).filter(|t| *t > 0.0);
    f.abr = Some(abr).filter(|a| *a > 0.0);
    Some(f)
}

fn version_formats(versions: &[Value]) -> Vec<Format> {
    let mut out = Vec::new();
    for v in versions {
        let name = version_name(v["version"].as_u64());
        let Some(u) = jstr(v, &["url"]) else { continue };
        if u.contains(".ism") {
            continue;
        } else if u.contains(".mpd") {
            out.push(Format::dash(&format!("dash-{name}"), &u));
        } else if u.contains(".m3u8") {
            out.push(Format::hls(&format!("hls-{name}"), &u));
        } else if let Some(f) = mp4_format(&format!("http-{name}"), jstr(v, &["quality"]).as_deref(), &u) {
            out.push(f);
        }
    }
    out
}

/// "Artist ft. Featured - Title" and the main artist, from an `artists` list (`role`/`name`, or `artist.name`).
fn title_and_artist(track: &str, artists: &[Value]) -> (String, Option<String>) {
    let (mut main, mut featured) = (None, None);
    for a in artists {
        let name = jstr(a, &["name"]).or_else(|| jstr(a, &["artist", "name"]));
        if jstr(a, &["role"]).is_some_and(|r| r.eq_ignore_ascii_case("featured")) {
            featured = name;
        } else {
            main = name;
        }
    }
    let shown = match (&main, &featured) {
        (Some(m), Some(f)) => Some(format!("{m} ft. {f}")),
        (Some(m), None) => Some(m.clone()),
        _ => None,
    };
    (shown.map(|a| format!("{a} - {track}")).unwrap_or_else(|| track.to_string()), main)
}

async fn legacy(http: &Http, url: &str, id: &str) -> Result<Media> {
    let token = http
        .post_json("https://accounts.vevo.com/token", &json!({"client_id": CLIENT_ID, "grant_type": "urn:vevo:params:oauth:grant-type:anonymous"}), &[])
        .await?;
    let legacy = jstr(&token, &["legacy_token"]).ok_or_else(|| ExtractError::parse("Vevo: no API token"))?;
    let info = http.get_json(&format!("https://apiv2.vevo.com/video/{id}?token={legacy}"), &[]).await?;
    let mut versions: Vec<Value> = http
        .get_json(&format!("https://apiv2.vevo.com/video/{id}/streams?token={legacy}"), &[])
        .await
        .ok()
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default();
    if versions.is_empty() && url.starts_with("http") {
        if let Ok((_, html)) = http.get_text(url, &[]).await {
            if let Some(store) = initial_store(&html) {
                versions = store["default"]["streams"][id][0].as_array().cloned().unwrap_or_else(|| {
                    store["apollo"]["data"]
                        .as_object()
                        .into_iter()
                        .flatten()
                        .filter(|(k, _)| k.starts_with(&format!("{id}.streams")))
                        .map(|(_, v)| v.clone())
                        .collect()
                });
            }
        }
    }
    let track = jstr(&info, &["title"]).ok_or_else(|| ExtractError::unavailable("Vevo: video not found"))?;
    let (title, artist) = title_and_artist(&track, info["artists"].as_array().map(Vec::as_slice).unwrap_or(&[]));
    let ts = jstr(&info, &["releaseDate"]).and_then(|d| unix_from_iso(&d));
    Ok(Media {
        id: id.to_string(),
        title,
        extractor: "Vevo".into(),
        webpage_url: url.to_string(),
        uploader: artist,
        duration: jnum(&info, &["duration"]),
        view_count: info["views"]["total"].as_u64(),
        age_limit: info["isExplicit"].as_bool().map(|e| if e { 18 } else { 0 }),
        timestamp: ts,
        upload_date: ts.map(crate::extract::util::date_from_unix),
        tags: info["genres"].as_array().into_iter().flatten().filter_map(Value::as_str).take(1).map(str::to_string).collect(),
        formats: version_formats(&versions),
        ..Default::default()
    })
}

/// The embed player's answer for `isrc` under `partner`.
async fn embed(http: &Http, url: &str, isrc: &str, partner: &str) -> Result<Media> {
    let bearer = format!("Bearer {EMBED_BEARER}");
    let r = http
        .post_json("https://api.vevo.com/graphql", &json!({"query": SYN_QUERY, "variables": {"isrc": isrc, "partnerId": partner}}), &[("Authorization", &bearer)])
        .await?;
    let v = &r["data"]["synVideo"];
    if !v.is_object() || v["unavailable"].as_bool() == Some(true) {
        return Err(ExtractError::unavailable("Vevo: this video isn't available (Vevo's API and player no longer serve it)"));
    }
    let mut formats = Vec::new();
    if let Some(h) = jstr(v, &["hls"]) {
        formats.push(Format::hls("hls", &h));
    }
    for m in v["mp4"].as_array().into_iter().flatten() {
        if let Some(u) = jstr(m, &["url"]) {
            formats.extend(mp4_format("http", jstr(m, &["quality"]).as_deref(), &u).or_else(|| Some(Format::http("http", &u, "mp4"))));
        }
    }
    let track = jstr(v, &["title"]).unwrap_or_else(|| isrc.to_string());
    let (title, artist) = title_and_artist(&track, v["artists"].as_array().map(Vec::as_slice).unwrap_or(&[]));
    Ok(Media {
        id: isrc.to_string(),
        title,
        extractor: "Vevo".into(),
        webpage_url: url.to_string(),
        uploader: artist,
        thumbnail: jstr(v, &["thumbnail"]),
        duration: jnum(v, &["duration"]).map(|d| if d > 36000.0 { d / 1000.0 } else { d }),
        formats,
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some((kind, id)) = playlist_parts(url) {
        let (_, html) = http.get_text(url, &[]).await?;
        if query_param(url, "index").is_some() {
            static META: OnceLock<regex::Regex> = OnceLock::new();
            if let Some(c) = re(&META, r#"<meta[^>]+content=["']vevo://video/([^"']+)["']"#).captures(&html) {
                return Ok(Extracted::Url { url: format!("vevo:{}", &c[1]) });
            }
        }
        let store = initial_store(&html).ok_or_else(|| ExtractError::unavailable("Vevo: this page no longer lists videos"))?;
        let lists = &store["default"][format!("{kind}s")];
        let list = if kind == "playlist" { lists.as_object().and_then(|o| o.values().next()).cloned().unwrap_or_default() } else { lists[&id].clone() };
        let entries: Vec<Entry> = list["isrcs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|i| Entry { url: format!("vevo:{i}"), id: Some(i.to_string()), ..Default::default() })
            .collect();
        return Ok(Extracted::Playlist(Playlist {
            id: jstr(&list, &["playlistId"]).unwrap_or_else(|| id.clone()),
            title: jstr(&list, &["name"]).unwrap_or(id),
            extractor: "VevoPlaylist".into(),
            webpage_url: url.to_string(),
            uploader: None,
            entries,
        }));
    }
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let partner = query_param(url, "partnerId").unwrap_or_default();
    let m = match legacy(http, url, &id).await {
        Ok(m) if !m.formats.is_empty() => m,
        // The legacy API has been down since 2025; the embed API says why a video can't play.
        _ => embed(http, url, &id, &partner).await?,
    };
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(video_id("http://www.vevo.com/watch/hurts/somebody-to-die-for/GB1101300280").as_deref(), Some("GB1101300280"));
        assert_eq!(video_id("http://www.vevo.com/watch/GBUV71600656").as_deref(), Some("GBUV71600656"));
        assert_eq!(video_id("https://embed.vevo.com/?isrc=USH5V1923499&partnerId=4d61b777").as_deref(), Some("USH5V1923499"));
        assert_eq!(video_id("https://tv.vevo.com/watch/artist/janet-jackson/US0450100550").as_deref(), Some("US0450100550"));
        assert_eq!(video_id("vevo:USUV71402190").as_deref(), Some("USUV71402190"));
        assert_eq!(video_id("http://www.vevo.com/watch/genre/rock"), None);
        assert_eq!(playlist_parts("http://www.vevo.com/watch/genre/rock?index=0"), Some(("genre".into(), "rock".into())));
        assert!(matches("http://www.vevo.com/watch/genre/rock"));
        let f = mp4_format("http-level3", Some("high"), "https://x/tivev_high_1280x720_h264_2000_aac_128.mp4").unwrap();
        assert_eq!((f.format_id.as_str(), f.height, f.tbr), ("http-level3-high", Some(720), Some(2128.0)));
        let a = vec![json!({"name":"Lemaitre","role":"Main"}), json!({"name":"LoLo","role":"Featured"})];
        assert_eq!(title_and_artist("Wait", &a), ("Lemaitre ft. LoLo - Wait".into(), Some("Lemaitre".into())));
    }
}
