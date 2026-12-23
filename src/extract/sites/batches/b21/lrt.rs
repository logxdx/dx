//! LRT, Lithuanian public broadcasting: a Mediateka video or audio (`lrt.lt/mediateka/irasas/<id>/...`,
//! `archyvai.lrt.lt/...`, `/mediateka/video/<show>?episode=<id>`), a Radioteka recording
//! (`lrt.lt/radioteka/irasas/<id>/<slug>`) and a live channel (`lrt.lt/mediateka/tiesiogiai/<channel>`).

use super::common::{clean, loose_ts, search};
use crate::extract::sites::jwplayer;
use crate::extract::util::{date_from_unix, host, jstr, meta, path_parts, query_param, url_join};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

#[derive(Debug, PartialEq)]
enum Kind {
    Live(String),
    Vod(String),
    Radio(String, String),
}

fn kind(url: &str) -> Option<Kind> {
    let h = host(url);
    let p = path_parts(url);
    let p: Vec<&str> = p.iter().map(String::as_str).collect();
    let num = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
    match (h.as_str(), p.as_slice()) {
        ("lrt.lt", ["mediateka", "tiesiogiai", ch, ..]) => Some(Kind::Live(ch.to_string())),
        ("lrt.lt" | "archyvai.lrt.lt", ["mediateka", "irasas", id, ..]) if num(id) => Some(Kind::Vod(id.to_string())),
        ("lrt.lt" | "archyvai.lrt.lt", ["mediateka", "video", ..]) => {
            query_param(url, "episode").filter(|e| num(e)).map(Kind::Vod)
        }
        ("lrt.lt", ["radioteka", "irasas", id, slug, ..]) if num(id) => Some(Kind::Radio(id.to_string(), slug.to_string())),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn ts(media: &Value) -> Option<i64> {
    jstr(media, &["date"]).and_then(|d| loose_ts(&d))
}

fn tags(media: &Value) -> Vec<String> {
    media["tags"].as_array().into_iter().flatten().filter_map(|t| jstr(t, &["name"])).collect()
}

/// The `get_streams_url` of the channel this live page shows (the page lists every channel's).
fn live_streams_url(page: &str, channel: &str) -> Option<String> {
    let page = page.replace("\\\"", "\"").replace("\\/", "/");
    let re = crate::extract::util::regex_cached(r#""get_streams_url":"([^"]+)""#).ok()?;
    let mut first = None;
    for c in re.captures_iter(&page) {
        let m = c.get(0)?;
        let start = page[..m.start()].rfind('{').unwrap_or(0);
        let end = page[m.end()..].find('}').map(|e| m.end() + e).unwrap_or(page.len());
        let obj = &page[start..end];
        let u = c[1].to_string();
        if obj.contains(&format!("/tiesiogiai/{channel}?")) || obj.contains(&format!("/tiesiogiai/{channel}\"")) {
            return Some(u);
        }
        first.get_or_insert(u);
    }
    first
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Live(ch) => {
            let (_, page) = http.get_text(url, &[]).await?;
            let su = live_streams_url(&page, &ch).ok_or_else(|| ExtractError::parse("LRT: no stream link on the live page"))?;
            let d = http.get_json(&su, &[]).await?;
            let mut formats = Vec::new();
            if let Some(o) = d["response"]["data"].as_object() {
                for (k, v) in o {
                    let Some(u) = v.as_str().filter(|u| k.starts_with("content") && u.starts_with("http")) else { continue };
                    formats.push(Format::hls(&format!("hls-{k}"), u));
                }
            }
            if formats.is_empty() {
                return Err(ExtractError::unavailable("LRT: this channel is not streaming now"));
            }
            Ok(Extracted::Video(Media {
                id: ch.clone(),
                title: meta(&page, &["og:title"]).unwrap_or(ch),
                extractor: "LRTStream".into(),
                webpage_url: url.into(),
                is_live: Some(true),
                formats,
                ..Default::default()
            }))
        }
        Kind::Vod(id) => {
            let (_, page) = http.get_text(url, &[]).await?;
            let canonical = search(&page, &[r#"\\"(?:article|data)\\":\{[^}]*\\"url\\":\\"(/[^"\\]+)\\""#, r#"<link\s+rel="canonical"\s*href="(/[^"]+)""#])
                .ok_or_else(|| ExtractError::parse("LRT: no content link on the page"))?;
            let media = http
                .get_json(&format!("https://www.lrt.lt/servisai/stream_url/vod/media_info/?url={}", crate::extract::util::enc(&canonical)), &[])
                .await?;
            let item = &media["playlist_item"];
            if !item.is_object() {
                return Err(ExtractError::unavailable("LRT: no media for this recording"));
            }
            let mut item = item.clone();
            if let Some(f) = jstr(&item, &["file"]) {
                // The JW item holds a single `file` rather than `sources`.
                if item.get("sources").is_none() {
                    item["sources"] = serde_json::json!([{"file": f}]);
                }
            }
            if let Some(img) = jstr(&item, &["image"]) {
                item["image"] = Value::String(url_join("https://www.lrt.lt/", &img));
            }
            let mut m = jwplayer::media_from_item(&item, "LRTVOD", url)?;
            m.id = jstr(&media, &["id"]).unwrap_or(id);
            m.title = jstr(&media, &["title"]).unwrap_or(m.title);
            m.description = jstr(&media, &["content"]).and_then(|c| clean(&c));
            m.timestamp = ts(&media);
            m.upload_date = m.timestamp.map(date_from_unix);
            m.tags = tags(&media);
            m.channel = jstr(&media, &["playlist_item", "category"]);
            Ok(Extracted::Video(m))
        }
        Kind::Radio(id, slug) => {
            let media = http
                .get_json(&format!("https://www.lrt.lt/rest-api/media?url=/mediateka/irasas/{id}/{slug}"), &[])
                .await?;
            let file = jstr(&media, &["playlist_item", "file"]).ok_or_else(|| ExtractError::unavailable("LRT: no audio for this recording"))?;
            let ts = ts(&media);
            Ok(Extracted::Video(Media {
                id: id.clone(),
                title: jstr(&media, &["title"]).unwrap_or(id),
                extractor: "LRTRadio".into(),
                webpage_url: url.into(),
                description: jstr(&media, &["content"]).and_then(|c| clean(&c)),
                timestamp: ts,
                upload_date: ts.map(date_from_unix),
                tags: tags(&media),
                thumbnail: jstr(&media, &["playlist_item", "image"]).map(|i| url_join("https://www.lrt.lt/", &i)),
                formats: vec![Format::hls("hls", &file)],
                ..Default::default()
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(kind("https://www.lrt.lt/mediateka/tiesiogiai/lrt-opus"), Some(Kind::Live("lrt-opus".into())));
        assert_eq!(kind("https://www.lrt.lt/mediateka/irasas/2000127261/greita-ir-gardu"), Some(Kind::Vod("2000127261".into())));
        assert_eq!(kind("https://archyvai.lrt.lt/mediateka/irasas/2000077058/panorama-1989-baltijos-kelias"), Some(Kind::Vod("2000077058".into())));
        assert_eq!(
            kind("https://www.lrt.lt/mediateka/video/auksinis-protas-vasara?episode=2000420320&season=%2Fmediateka"),
            Some(Kind::Vod("2000420320".into()))
        );
        assert_eq!(
            kind("https://www.lrt.lt/radioteka/irasas/2000359728/nemarios-eiles?season=x"),
            Some(Kind::Radio("2000359728".into(), "nemarios-eiles".into()))
        );
        assert!(!matches("https://www.lrt.lt/naujienos/lietuvoje/2/123"));
        assert!(!matches("https://www.lrt.lt/mediateka/video/auksinis-protas"));
    }

    #[test]
    fn picks_the_channel() {
        let page = r#"{\"channel\":\"LTV1\",\"stream_embed\":\"https://www.lrt.lt/mediateka/tiesiogiai/lrt-televizija?embed\",\"get_streams_url\":\"https://x/?channel=LTV1\"},{\"stream_embed\":\"https://www.lrt.lt/mediateka/tiesiogiai/lrt-opus?embed\",\"get_streams_url\":\"https://x/?channel=Opus\"}"#;
        assert_eq!(live_streams_url(page, "lrt-opus").as_deref(), Some("https://x/?channel=Opus"));
        assert_eq!(live_streams_url(page, "other").as_deref(), Some("https://x/?channel=LTV1"));
    }
}
