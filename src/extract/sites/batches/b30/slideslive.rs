//! SlidesLive (`slideslive.com/<id>[/<slug>]`, `slideslive.com/embed/[presentation/]<id>`): the embed page's player
//! token opens `slideslive.com/player/<id>`, an M3U8-like list of `#EXT-SL-*` tags naming the presentation's video
//! service: its own CDN ("yoda": HLS and DASH masters), a direct file ("url"), or YouTube / Vimeo, handed to those
//! extractors. Embed-only presentations are fetched with the allowed site as Referer (or the `embed_parent_url` /
//! `embed_container_origin` the link carries). Slide images and per-slide clips are not read. The site sits behind a
//! Cloudflare check that refuses some clients: answered BLOCKED.

use super::common::search;
use crate::extract::util::{enc, path_parts, query_param, smuggle_referer, unix_from_iso, date_from_unix};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle, Thumbnail};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};

fn video_id(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    if !matches!(u.scheme(), "http" | "https") || u.host_str()? != "slideslive.com" {
        return None;
    }
    let p = path_parts(url);
    let id = match p.as_slice() {
        [e, pr, id, ..] if e == "embed" && pr == "presentation" => id,
        [e, id, ..] if e == "embed" => id,
        [id, ..] => id,
        _ => return None,
    };
    let digits: String = id.chars().take_while(|c| c.is_ascii_digit()).collect();
    (!digits.is_empty()).then_some(digits)
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// The `#EXT-SL-<TAG>:<value>` lines of the player answer, by tag.
fn player_info(text: &str) -> HashMap<String, String> {
    text.lines()
        .filter_map(|l| l.strip_prefix("#EXT-SL-"))
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.to_string(), v.trim().to_string()))
        .collect()
}

async fn embed_page(http: &Http, id: &str, referer: Option<&str>, origin: Option<&str>) -> Result<(String, String)> {
    let mut u = format!("https://slideslive.com/embed/presentation/{id}");
    let mut q = Vec::new();
    if let Some(r) = referer {
        q.push(format!("embed_parent_url={}", enc(r)));
    }
    if let Some(o) = origin {
        q.push(format!("embed_container_origin={}", enc(o)));
    }
    if !q.is_empty() {
        u = format!("{u}?{}", q.join("&"));
    }
    let mut h: Vec<(&str, &str)> = Vec::new();
    if let Some(r) = referer {
        h.push(("Referer", r));
    }
    if let Some(o) = origin {
        h.push(("Origin", o));
    }
    http.get_text(&u, &h).await
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let referer = query_param(url, "embed_parent_url");
    let origin = query_param(url, "embed_container_origin");
    let (final_url, mut html) = embed_page(http, &id, referer.as_deref(), origin.as_deref()).await?;
    if final_url.contains("domain_not_allowed") {
        let domain = url::Url::parse(&final_url)
            .ok()
            .and_then(|u| u.query_pairs().find(|(k, _)| k == "allowed_domains[]").map(|(_, v)| v.into_owned()))
            .ok_or_else(|| ExtractError::new("EXTRACT_FAILED", "SlidesLive: this is an embed-only presentation; pass the embedding page with --referer"))?;
        html = embed_page(http, &id, Some(&format!("https://{domain}/")), Some(&format!("https://{domain}"))).await?.1;
    }
    let token = search(&html, &[r#"data-player-token="([^"]+)""#]).ok_or_else(|| ExtractError::parse("SlidesLive: no player token on the embed page"))?;
    let (_, text) = http.get_text(&format!("https://slideslive.com/player/{id}?player_token={}", enc(&token)), &[]).await?;
    let info = player_info(&text);
    let service = info.get("VOD-VIDEO-SERVICE-NAME").map(|s| s.to_ascii_lowercase()).unwrap_or_default();
    let service_id = info.get("VOD-VIDEO-ID").cloned().unwrap_or_default();
    let title = info.get("PRESENTATION-TITLE").cloned().filter(|t| !t.is_empty()).unwrap_or_else(|| format!("SlidesLive {id}"));
    match service.as_str() {
        "youtube" if !service_id.is_empty() => return Ok(Extracted::Url { url: format!("https://www.youtube.com/watch?v={service_id}") }),
        "vimeo" if !service_id.is_empty() => {
            return Ok(Extracted::Url { url: smuggle_referer(&format!("https://player.vimeo.com/video/{service_id}"), url) })
        }
        _ => {}
    }
    let formats = match service.as_str() {
        "url" if service_id.starts_with("http") => {
            let ext = crate::extract::util::url_ext(&service_id).unwrap_or_else(|| "mp4".into());
            if ext == "m3u8" {
                vec![Format::hls("hls", &service_id)]
            } else {
                vec![Format::http("url", &service_id, &ext)]
            }
        }
        "yoda" => {
            let servers: Value = info.get("VOD-VIDEO-SERVERS").and_then(|s| serde_json::from_str(s).ok()).unwrap_or(Value::Null);
            let cdn = servers[0].as_str().ok_or_else(|| ExtractError::parse("SlidesLive: no video server named"))?;
            vec![Format::hls("hls", &format!("https://{cdn}/{service_id}/master.m3u8")), Format::dash("dash", &format!("https://{cdn}/{service_id}/master.mpd"))]
        }
        other => return Err(ExtractError::parse(format!("SlidesLive: unknown video service {other:?}"))),
    };
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    let subs: Value = info.get("VOD-SUBTITLES").and_then(|s| serde_json::from_str(s).ok()).unwrap_or(Value::Null);
    for s in subs.as_array().into_iter().flatten() {
        let Some(u) = s["webvtt_url"].as_str().filter(|u| u.starts_with("http")) else { continue };
        subtitles.entry(s["language"].as_str().unwrap_or("en").to_string()).or_default().push(Subtitle { url: u.to_string(), ext: "vtt".into(), name: None });
    }
    let thumb = info.get("PRESENTATION-THUMBNAIL").filter(|t| t.starts_with("http")).cloned();
    let ts = info.get("PRESENTATION-UPDATED-AT").and_then(|t| unix_from_iso(t));
    Ok(Extracted::Video(Media {
        id,
        title,
        extractor: "SlidesLive".into(),
        webpage_url: url.to_string(),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        is_live: Some(info.get("PLAYLIST-TYPE").map(String::as_str) != Some("vod")).filter(|l| *l),
        thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), width: None, height: None }).collect(),
        thumbnail: thumb,
        subtitles,
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_player_tags() {
        assert_eq!(video_id("https://slideslive.com/38902413/gcc-ia16-backend").as_deref(), Some("38902413"));
        assert_eq!(video_id("https://slideslive.com/embed/presentation/38925850").as_deref(), Some("38925850"));
        assert_eq!(video_id("https://slideslive.com/embed/38925850").as_deref(), Some("38925850"));
        assert_eq!(video_id("https://slideslive.com/38979920/").as_deref(), Some("38979920"));
        assert!(!matches("https://slideslive.com/"));
        assert!(!matches("https://slideslive.com/about"));
        let text = "#EXTM3U\n#EXT-SL-PRESENTATION-TITLE:GCC IA-16 backend\n#EXT-SL-PLAYLIST-TYPE:vod\n#EXT-SL-VOD-VIDEO-SERVICE-NAME:YODA\n\
            #EXT-SL-VOD-VIDEO-ID:a/b/c\n#EXT-SL-VOD-VIDEO-SERVERS:[\"d2ygwrecguqg66.cloudfront.net\"]\n\
            #EXT-SL-VOD-SUBTITLES:[{\"language\":\"en\",\"webvtt_url\":\"https://s/en.vtt\"}]\n";
        let i = player_info(text);
        assert_eq!(i["PRESENTATION-TITLE"], "GCC IA-16 backend");
        assert_eq!(i["VOD-VIDEO-SERVICE-NAME"], "YODA");
        let servers: Value = serde_json::from_str(&i["VOD-VIDEO-SERVERS"]).unwrap();
        assert_eq!(servers[0], "d2ygwrecguqg66.cloudfront.net");
    }
}
