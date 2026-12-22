//! Condé Nast's video player (WIRED, The New Yorker, Vanity Fair, GQ, Vogue, Ars Technica, ... and
//! `player.cnevids.com` embeds): `<brand>.com/video/watch/<slug>` pages and `/video/series/<slug>` lists, read through
//! the player's `embed-api.json` (HLS, MP4/WebM files, captions).

use super::common::search;
use crate::extract::util::{date_from_unix, html_unescape, jnum, json_after, jstr, mime_ext, path_parts, url_ext, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;

const SITES: &[&str] = &[
    "allure", "architecturaldigest", "arstechnica", "bonappetit", "brides", "cnevids", "cntraveler", "details", "epicurious",
    "glamour", "golfdigest", "gq", "newyorker", "self", "teenvogue", "vanityfair", "vogue", "wired", "wmagazine",
];

enum Kind {
    /// A player link: video id, player id, target element.
    Embed(String, Option<String>, Option<String>),
    /// A site page (`watch`, `video`) or a series list.
    Page { series: bool },
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn is_oid(s: &str) -> bool {
    s.len() == 24 && s.chars().all(|c| c.is_ascii_hexdigit())
}

fn kind(url: &str) -> Option<Kind> {
    let u = url::Url::parse(url).ok()?;
    let h = u.host_str()?.to_ascii_lowercase();
    let (sub, rest) = h.split_once('.')?;
    let site = rest.strip_suffix(".com")?;
    if !matches!(sub, "video" | "www" | "player" | "player-backend") || !SITES.contains(&site) {
        return None;
    }
    let p = path_parts(url);
    let p: Vec<&str> = p.iter().map(String::as_str).collect();
    let id = |s: &str| Some(s.trim_end_matches(".js").to_string()).filter(|s| is_oid(s));
    let target = || u.query_pairs().find(|(k, _)| k == "target").map(|(_, v)| v.into_owned());
    match p.as_slice() {
        ["embed" | "embedjs", v, rest @ ..] => Some(Kind::Embed(id(v)?, rest.first().and_then(|x| id(x)), target())),
        ["script" | "inline", "video", v, ..] => Some(Kind::Embed(id(v)?, None, target())),
        ["series", _, ..] | ["video", "series", _, ..] => Some(Kind::Page { series: true }),
        ["watch" | "video", _, ..] => Some(Kind::Page { series: false }),
        _ => None,
    }
}

/// The player's `video` object for `video_id`.
async fn video_info(http: &Http, video_id: &str, player: Option<&str>, target: Option<&str>) -> Result<Value> {
    let mut q = format!("videoId={video_id}&embedType=inline");
    if let Some(p) = player {
        q.push_str(&format!("&playerId={p}"));
    }
    if let Some(t) = target {
        q.push_str(&format!("&target={}", crate::extract::util::enc(t)));
    }
    let api = http.get_json(&format!("https://player.cnevids.com/embed-api.json?{q}"), &[]).await;
    if let Ok(v) = &api {
        if v["video"].is_object() {
            return Ok(v["video"].clone());
        }
    }
    // The older inline script: `var config = {...};`.
    let t = target.unwrap_or("embedplayer");
    let (_, js) = http.get_text(&format!("https://player.cnevids.com/inline/video/{video_id}.js?target={t}"), &[]).await?;
    json_after(&js, "var config =")
        .and_then(|c| c.get("video").cloned())
        .ok_or_else(|| api.err().unwrap_or_else(|| ExtractError::unavailable("Condé Nast: video not found")))
}

fn media_from(v: &Value, page: &str) -> Result<Media> {
    let id = jstr(v, &["id"]).unwrap_or_default();
    let mut formats = Vec::new();
    for s in v["sources"].as_array().into_iter().flatten() {
        let Some(src) = jstr(s, &["src"]) else { continue };
        let ty = jstr(s, &["type"]).unwrap_or_default();
        let ext = mime_ext(&ty).map(str::to_string).or_else(|| url_ext(&src)).unwrap_or_else(|| "mp4".into());
        if ext == "m3u8" {
            formats.push(Format::hls("hls", &src));
            continue;
        }
        let quality = jstr(s, &["quality"]);
        let fid = jstr(s, &["asset_name"]).unwrap_or_else(|| match &quality {
            Some(q) => format!("{ext}-{q}"),
            None => ext.clone(),
        });
        let mut f = Format::http(&fid, &src, &ext);
        let high = quality.as_deref() == Some("high") || fid.ends_with("-high");
        f.preference = Some(if high { 1 } else { 0 });
        formats.push(f);
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Condé Nast: this video has no playable sources"));
    }
    let mut subtitles = BTreeMap::new();
    if let Some(caps) = v["captions"].as_object() {
        for (t, c) in caps {
            let Some(src) = jstr(c, &["src"]) else { continue };
            let ext = match t.as_str() {
                "vtt" => "vtt",
                "srt" => "srt",
                "tml" => "ttml",
                _ => continue,
            };
            subtitles.entry("en".to_string()).or_insert_with(Vec::new).push(Subtitle { url: src, ext: ext.into(), name: None });
        }
    }
    let ts = jstr(v, &["premiere_date"]).as_deref().and_then(unix_from_iso);
    let strs = |k: &str| v[k].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect::<Vec<_>>()).unwrap_or_default();
    Ok(Media {
        title: jstr(v, &["title"]).unwrap_or_else(|| id.clone()),
        id,
        extractor: "condenast".into(),
        webpage_url: page.to_string(),
        thumbnail: jstr(v, &["poster_frame"]),
        uploader: jstr(v, &["brand"]),
        duration: jnum(v, &["duration"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        tags: strs("tags"),
        formats,
        subtitles,
        ..Default::default()
    })
}

/// The video id (and player id) of a site page.
fn page_params(html: &str) -> Option<(String, Option<String>, Option<String>)> {
    if let Some(state) = json_after(html, "__PRELOADED_STATE__ =").or_else(|| json_after(html, "__PRELOADED_STATE__=")) {
        if let Some(id) = jstr(&state, &["transformed", "video", "id"]) {
            return Some((id, None, jstr(&state, &["transformed", "video", "description"]).map(|d| d.trim().to_string())));
        }
    }
    if let Some(id) = search(html, &[r#"(?:data-video-id=|currentVideoId\s*=\s*)["']([\da-f]{24})"#]) {
        return Some((id, None, None));
    }
    let tag = search(html, &[r#"(<[^>]+data-js="video-player"[^>]+>)"#])?;
    let attr = |n: &str| search(&tag, &[&format!(r#"\b{n}=["']([^"']+)"#)]);
    Some((attr("data-video")?, attr("data-player"), None))
}

fn series_entries(page: &str, html: &str) -> Vec<Entry> {
    let re = Regex::new(r#"href="((?:https?://[^"/]+)?/(?:video/)?watch/[^"?#]+)"#).unwrap();
    let mut seen = Vec::new();
    for c in re.captures_iter(html) {
        let u = crate::extract::util::url_join(page, &html_unescape(&c[1]));
        if !seen.contains(&u) {
            seen.push(u);
        }
    }
    seen.into_iter().map(|url| Entry { url, ..Default::default() }).collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Embed(id, player, target) => {
            let v = video_info(http, &id, player.as_deref(), target.as_deref()).await?;
            Ok(Extracted::Video(media_from(&v, url)?))
        }
        Kind::Page { series } => {
            let (page, html) = http.get_text(url, &[]).await?;
            match page_params(&html) {
                Some((id, player, desc)) if !series => {
                    let v = video_info(http, &id, player.as_deref(), None).await?;
                    let mut m = media_from(&v, &page)?;
                    m.description = desc.filter(|d| !d.is_empty()).or_else(|| jstr(&v, &["description"]));
                    Ok(Extracted::Video(m))
                }
                _ => {
                    let entries = series_entries(&page, &html);
                    if entries.is_empty() {
                        return Err(ExtractError::unavailable("Condé Nast: no video on this page"));
                    }
                    let title = crate::extract::util::meta(&html, &["og:title"]).or_else(|| crate::extract::util::html_title(&html)).unwrap_or_default();
                    Ok(Extracted::Playlist(Playlist {
                        id: path_parts(&page).last().cloned().unwrap_or_default(),
                        title,
                        extractor: "condenast".into(),
                        webpage_url: page,
                        uploader: None,
                        entries,
                    }))
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn url_kinds() {
        assert!(matches!(kind("http://video.wired.com/watch/3d-printed-speakers-lit-with-led"), Some(Kind::Page { series: false })));
        assert!(matches!(kind("https://www.vanityfair.com/video/watch/vf-quiz-show-squid-game-s3"), Some(Kind::Page { series: false })));
        assert!(matches!(kind("https://www.wired.com/video/series/autocomplete-interviews"), Some(Kind::Page { series: true })));
        match kind("http://player.cnevids.com/embedjs/55f9cf8b61646d1acf00000c/5511d76261646d5566020000.js") {
            Some(Kind::Embed(v, p, None)) => assert_eq!((v.as_str(), p.as_deref()), ("55f9cf8b61646d1acf00000c", Some("5511d76261646d5566020000"))),
            _ => panic!("embedjs"),
        }
        match kind("https://player.cnevids.com/inline/video/59138decb57ac36b83000005.js?target=js-cne-player") {
            Some(Kind::Embed(v, None, Some(t))) => assert_eq!((v.as_str(), t.as_str()), ("59138decb57ac36b83000005", "js-cne-player")),
            _ => panic!("inline"),
        }
        assert!(matches!(kind("http://player-backend.cnevids.com/script/video/59138decb57ac36b83000005.js"), Some(Kind::Embed(..))));
        assert!(kind("https://www.wired.com/story/some-article/").is_none());
        assert!(kind("https://www.example.com/video/watch/x").is_none());
    }

    #[test]
    fn video_object() {
        let v = json!({"id":"55f9cf8b61646d1acf00000c","title":"3D keys","brand":"arstechnica","duration":180,
            "premiere_date":"2015-09-16T20:22:00+00:00","tags":["ars technica"],
            "sources":[{"type":"application/x-mpegURL","src":"http://d/m.m3u8","asset_name":"hls-ios"},
                       {"type":"video/mp4","src":"http://d/high.mp4","asset_name":"mp4-high"},
                       {"type":"video/webm","src":"http://d/low.webm","quality":"low"}],
            "captions":{"vtt":{"src":"http://d/c.vtt"},"tml":{"src":"http://d/c.ttml"},"x":{"src":"y"}}});
        let m = media_from(&v, "http://p").unwrap();
        assert_eq!(m.formats.iter().map(|f| f.format_id.as_str()).collect::<Vec<_>>(), vec!["hls", "mp4-high", "webm-low"]);
        assert_eq!(m.upload_date.as_deref(), Some("20150916"));
        assert_eq!(m.subtitles["en"].len(), 2);
        let h = r#"<script>window.__PRELOADED_STATE__ = {"transformed":{"video":{"id":"6862f999c1afbc5ff06b4803","description":" d "}}};</script>"#;
        assert_eq!(page_params(h), Some(("6862f999c1afbc5ff06b4803".into(), None, Some("d".into()))));
        let h = r#"<div id="p1" data-js="video-player" data-video="59138decb57ac36b83000005" data-player="5511d76261646d5566020000">"#;
        assert_eq!(page_params(h).map(|p| p.1), Some(Some("5511d76261646d5566020000".into())));
    }
}
