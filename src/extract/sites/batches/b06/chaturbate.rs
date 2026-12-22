//! Chaturbate live rooms (`chaturbate.com|eu|global/<room>`, `/fullvideo/?b=<room>`, language subdomains), as
//! yt-dlp's Chaturbate extractor: the `get_edge_hls_url_ajax` API gives a live room's HLS playlist (else the room
//! page's `initialRoomDossier` does). An offline room answers `NOT_LIVE`.

use super::common::{fetch, media, rx, search};
use crate::extract::util::html_unescape;
use crate::extract::{ExtractError, Extracted, Format, Http, Result};
use serde_json::Value;

const RESERVED: &[&str] = &[
    "accounts", "affiliates", "api", "auth", "apps", "contest", "external_link", "followed-cams", "photo_videos",
    "privacy", "security", "supporter", "tags", "terms", "tipping", "tube", "2257", "contact", "jobs", "law_enforcement",
    "male-cams", "female-cams", "couple-cams", "trans-cams", "spy-on-cams", "get_edge_hls_url_ajax", "static",
];

fn room(url: &str) -> Option<(String, String)> {
    let c = rx(r"^https?://(?:[^/]+\.)?chaturbate\.(com|eu|global)/(?:fullvideo/?\?.*?\bb=)?([^/?&#]+)").captures(url)?;
    let id = c[2].to_string();
    if RESERVED.contains(&id.to_ascii_lowercase().as_str()) || id == "fullvideo" {
        return None;
    }
    Some((c[1].to_string(), id))
}

pub fn matches(url: &str) -> bool {
    room(url).is_some()
}

fn status_error(status: &str, id: &str) -> Option<ExtractError> {
    Some(match status {
        "offline" => ExtractError::new("NOT_LIVE", format!("Chaturbate: {id} is offline now")),
        "private" => ExtractError::unavailable(format!("Chaturbate: {id} is in a private show")),
        "away" => ExtractError::unavailable(format!("Chaturbate: {id} is away")),
        "password protected" => ExtractError::login(format!("Chaturbate: {id}'s room is password protected")),
        "hidden" => ExtractError::unavailable(format!("Chaturbate: {id} has a hidden session in progress")),
        _ => return None,
    })
}

fn base_media(id: &str, page_url: &str) -> crate::extract::Media {
    let mut m = media("chaturbate", id, id, page_url);
    m.uploader = Some(id.to_string());
    m.thumbnail = Some(format!("https://roomimg.stream.highwebmedia.com/ri/{id}.jpg"));
    m.is_live = Some(true);
    m
}

fn live(id: &str, page_url: &str, hls: &[String]) -> Extracted {
    let mut m = base_media(id, page_url);
    for u in hls {
        let fid = if u.contains("_fast") { "hls-fast" } else if u.contains("_slow") { "hls-slow" } else { "hls" };
        let mut f = Format::hls(fid, u);
        if fid == "hls-fast" {
            f.preference = Some(-10);
        }
        m.formats.push(f);
    }
    Extracted::Video(m)
}

/// One video variant of a master playlist, numbered as dx's stream engine numbers them (`v<n>` in `STREAM-INF`
/// order, `a<n>` in audio `EXT-X-MEDIA` order).
#[derive(Debug, PartialEq)]
struct Variant {
    id: String,
    width: Option<u32>,
    height: Option<u32>,
    bandwidth: Option<f64>,
    codecs: Option<String>,
    audio_id: Option<String>,
}

fn attr(line: &str, name: &str) -> Option<String> {
    let c = rx(&format!(r#"(?:^|[:,]){name}=(?:"([^"]*)"|([^,]*))"#)).captures(line)?;
    c.get(1).or(c.get(2)).map(|m| m.as_str().to_string())
}

fn master_variants(master: &str) -> Vec<Variant> {
    // Audio renditions: (index, group, default).
    let audio: Vec<(usize, String, bool)> = master
        .lines()
        .filter(|l| l.starts_with("#EXT-X-MEDIA:") && attr(l, "TYPE").as_deref() == Some("AUDIO"))
        .enumerate()
        .filter(|(_, l)| attr(l, "URI").is_some_and(|u| !u.is_empty()))
        .map(|(i, l)| (i, attr(l, "GROUP-ID").unwrap_or_default(), attr(l, "DEFAULT").as_deref() == Some("YES")))
        .collect();
    let mut out = Vec::new();
    for (i, l) in master.lines().filter(|l| l.starts_with("#EXT-X-STREAM-INF:")).enumerate() {
        let (w, h) = attr(l, "RESOLUTION")
            .and_then(|r| r.split_once(['x', 'X']).map(|(w, h)| (w.parse().ok(), h.parse().ok())))
            .unwrap_or((None, None));
        let audio_id = attr(l, "AUDIO").and_then(|g| {
            let group: Vec<&(usize, String, bool)> = audio.iter().filter(|a| a.1 == g).collect();
            group.iter().find(|a| a.2).or(group.first()).map(|a| format!("a{}", a.0))
        });
        out.push(Variant {
            id: format!("v{i}"),
            width: w,
            height: h,
            bandwidth: attr(l, "BANDWIDTH").and_then(|b| b.parse::<f64>().ok()),
            codecs: attr(l, "CODECS"),
            audio_id,
        });
    }
    out
}

/// A room's stream as formats the engine opens without reading the master playlist first. Each link the API
/// gives opens its master playlist once only, so the master is read here with one link and the formats carry a
/// second, unused one for the download.
async fn api_url(http: &Http, tld: &str, id: &str, page_url: &str) -> Value {
    http.post_form(
        &format!("https://chaturbate.{tld}/get_edge_hls_url_ajax/"),
        &[("room_slug", id)],
        &[("X-Requested-With", "XMLHttpRequest"), ("Accept", "application/json"), ("Referer", page_url)],
    )
    .await
    .ok()
    .and_then(|b| serde_json::from_str::<Value>(&b).ok())
    .unwrap_or(Value::Null)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (tld, id) = room(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let page_url = format!("https://chaturbate.{tld}/{id}/");
    let api = api_url(http, &tld, &id, &page_url).await;
    if let Some(u) = api["url"].as_str().filter(|u| u.starts_with("http")) {
        let variants = match http.get_text(u, &[]).await {
            Ok((_, master)) if master.starts_with("#EXTM3U") => master_variants(&master),
            _ => Vec::new(),
        };
        let fresh = api_url(http, &tld, &id, &page_url).await;
        let fresh = fresh["url"].as_str().filter(|u| u.starts_with("http"));
        let (Some(fresh), false) = (fresh, variants.is_empty()) else {
            return Ok(live(&id, &page_url, &[u.to_string()]));
        };
        let mut m = base_media(&id, &page_url);
        for v in variants {
            let mut f = Format::hls(&v.height.map(|h| format!("hls-{h}p")).unwrap_or_else(|| format!("hls-{}", v.id)), fresh);
            f.width = v.width;
            f.height = v.height;
            f.tbr = v.bandwidth.map(|b| b / 1000.0);
            f.vcodec = v.codecs.as_deref().and_then(|c| c.split(',').find(|c| c.trim().starts_with("avc") || c.trim().starts_with("hvc")).map(|c| c.trim().to_string()));
            f.variant_id = Some(v.id);
            f.audio_id = v.audio_id;
            f.format_note = Some("hls".into());
            m.formats.push(f);
        }
        return Ok(Extracted::Video(m));
    }
    let status = api["room_status"].as_str().unwrap_or("");
    if let Some(e) = status_error(status, &id) {
        return Err(e);
    }
    if status == "public" {
        return Err(ExtractError::new("GEO_BLOCKED", format!("Chaturbate: {id} is live but not shown in your country")));
    }

    // The room page, as the site's older player read it.
    let (_, page) = fetch(http, "Chaturbate", &page_url, &[]).await?;
    let mut found: Vec<String> = Vec::new();
    if let Some(raw) = search(&page, &[r#"initialRoomDossier\s*=\s*"((?:[^"\\]|\\.)+)""#]) {
        let unescaped = lowercase_escape(&raw);
        if let Ok(d) = serde_json::from_str::<Value>(&unescaped) {
            if let Some(u) = d["hls_source"].as_str().filter(|u| u.starts_with("http")) {
                found.push(u.to_string());
            }
        }
    }
    if found.is_empty() {
        for c in rx(r"\\u002[27](http.+?\.m3u8.*?)\\u002[27]").captures_iter(&page) {
            found.push(lowercase_escape(&c[1]));
        }
    }
    let mut urls: Vec<String> = Vec::new();
    for u in found {
        for v in [u.clone(), u.replace("_fast", "")] {
            if !urls.contains(&v) {
                urls.push(v);
            }
        }
    }
    if urls.is_empty() {
        let err = search(
            &page,
            &[r#"<span[^>]+class=["']desc_span["'][^>]*>([^<]+)</span>"#, r#"<div[^>]+id=["']defchat["'][^>]*>\s*<p><strong>([^<]+)<"#],
        );
        if err.is_none() && ["Room is currently offline", "offline_tipping", "tip_offline"].iter().any(|p| page.contains(p)) {
            return Err(status_error("offline", &id).unwrap());
        }
        return Err(match err {
            Some(e) => ExtractError::unavailable(format!("Chaturbate: {}", html_unescape(e.trim()))),
            None if status.is_empty() => ExtractError::parse("Chaturbate: no stream found"),
            None => ExtractError::parse(format!("Chaturbate: no stream found (room status \"{status}\")")),
        });
    }
    Ok(live(&id, &page_url, &urls))
}

/// `\u0022` style escapes decoded (yt-dlp's `lowercase_escape`).
fn lowercase_escape(s: &str) -> String {
    rx(r"\\u([0-9a-fA-F]{4})")
        .replace_all(s, |c: &regex::Captures| {
            u32::from_str_radix(&c[1], 16).ok().and_then(char::from_u32).map(|c| c.to_string()).unwrap_or_default()
        })
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rooms() {
        assert_eq!(room("https://www.chaturbate.com/siswet19/"), Some(("com".into(), "siswet19".into())));
        assert_eq!(room("https://chaturbate.com/fullvideo/?b=caylin"), Some(("com".into(), "caylin".into())));
        assert_eq!(room("https://en.chaturbate.com/siswet19/"), Some(("com".into(), "siswet19".into())));
        assert_eq!(room("https://chaturbate.eu/fullvideo/?b=caylin"), Some(("eu".into(), "caylin".into())));
        assert_eq!(room("https://chaturbate.global/siswet19/"), Some(("global".into(), "siswet19".into())));
        assert!(room("https://chaturbate.com/tags/").is_none());
        assert!(room("https://chaturbate.com/").is_none());
        assert_eq!(lowercase_escape(r"{\u0022hls_source\u0022: \u0022https://x/a.m3u8\u0022}"), r#"{"hls_source": "https://x/a.m3u8"}"#);
        assert_eq!(status_error("offline", "x").unwrap().code, "NOT_LIVE");
    }

    #[test]
    fn variants() {
        let master = "#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"audio_aac_128\",NAME=\"A\",DEFAULT=YES,URI=\"/a5.m3u8\"\n\
            #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"audio_aac_96\",NAME=\"B\",DEFAULT=YES,URI=\"/a4.m3u8\"\n\
            #EXT-X-STREAM-INF:BANDWIDTH=896000,RESOLUTION=640x360,CODECS=\"avc1.42c01e,mp4a.40.2\",AUDIO=\"audio_aac_96\"\n/v0.m3u8\n\
            #EXT-X-STREAM-INF:BANDWIDTH=5096000,RESOLUTION=1920x1080,CODECS=\"avc1.640028,mp4a.40.2\",AUDIO=\"audio_aac_128\"\n/v1.m3u8\n";
        let v = master_variants(master);
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].id, "v0");
        assert_eq!(v[0].height, Some(360));
        assert_eq!(v[0].audio_id.as_deref(), Some("a1"));
        assert_eq!(v[1].audio_id.as_deref(), Some("a0"));
        assert_eq!(v[1].codecs.as_deref(), Some("avc1.640028,mp4a.40.2"));
    }
}
