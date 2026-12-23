//! ITV (UK): Hub episodes (`itv.com/hub/<show>/<id>`: the page's player attributes, then the iOS playlist API with
//! the page's `hmac`; UK only) and ITV News / BTCC articles (`itv.com/news/...`, `itv.com/btcc/...`: their Brightcove
//! videos, handed to dx's Brightcove extractor).

use super::common::{cap, next_data, search};
use crate::extract::util::{html_unescape, jstr, meta};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle};
use serde_json::{json, Value};

const HUB_RE: &str = r"^https?://(?:www\.)?itv\.com/hub/[^/]+/([0-9a-zA-Z]+)";
const ARTICLE_RE: &str = r"^https?://(?:www\.)?itv\.com/(?:news|btcc)/(?:[^/]+/)*([^/?#&]+)";

pub fn matches(url: &str) -> bool {
    cap(HUB_RE, url, "").is_some() || cap(ARTICLE_RE, url, "").is_some()
}

/// ITV's servers reset connections from outside the UK.
fn geo(e: ExtractError) -> ExtractError {
    match e.code {
        "NETWORK" | "HTTP_FORBIDDEN" => ExtractError::new("GEO_BLOCKED", format!("ITV refused the request (ITV serves the UK only): {}", e.message)),
        _ => e,
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(id) = cap(HUB_RE, url, "") {
        return hub(http, url, &id).await;
    }
    let id = cap(ARTICLE_RE, url, "").ok_or_else(|| ExtractError::unsupported(url))?;
    article(http, url, &id).await
}

/// The attributes of the first tag matching `tag_re`.
fn attrs(tag: &str) -> std::collections::HashMap<String, String> {
    let re = crate::extract::util::regex_cached(r#"([\w-]+)\s*=\s*(?:"([^"]*)"|'([^']*)')"#).expect("re");
    re.captures_iter(tag)
        .map(|c| (c[1].to_ascii_lowercase(), html_unescape(c.get(2).or(c.get(3)).map(|m| m.as_str()).unwrap_or(""))))
        .collect()
}

/// The last (platform tag, featureset) of `variants` whose featureset passes `want` (yt-dlp prefers the last).
fn pick_variant(variants: &Value, want: impl Fn(&[Value]) -> bool) -> Option<(String, Value)> {
    let map = variants.as_object()?;
    map.iter().rev().find_map(|(tag, sets)| sets.as_array()?.iter().find(|fs| fs.as_array().is_some_and(|a| want(a))).map(|fs| (tag.clone(), fs.clone())))
}

fn playlist_body(platform_tag: &str, featureset: &Value) -> Value {
    json!({
        "user": {"itvUserId": "", "entitlements": [], "token": ""},
        "device": {"manufacturer": "Safari", "model": "5", "os": {"name": "Windows NT", "version": "6.1", "type": "desktop"}},
        "client": {"version": "4.1"},
        "variantAvailability": {"featureset": {"min": featureset, "max": featureset}, "platformTag": platform_tag},
    })
}

async fn hub(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let (_, page) = http.get_text(url, &[]).await.map_err(geo)?;
    let tag = search(&page, &[r#"(?s)(<[^>]+id="video"[^>]*>)"#]).ok_or_else(|| ExtractError::unavailable("ITV: no player in this page"))?;
    let params = attrs(&tag);
    let variants: Value = params.get("data-video-variants").and_then(|v| serde_json::from_str(v).ok()).unwrap_or_default();
    let (ptag, fset) = pick_variant(&variants, |a| {
        let two: Vec<&str> = a.iter().take(2).filter_map(|x| x.as_str()).collect();
        two.len() == 2 && two.contains(&"aes") && two.contains(&"hls")
    })
    .ok_or_else(|| ExtractError::unavailable("ITV: no downloads available"))?;
    let playlist_url = params
        .get("data-video-playlist")
        .or_else(|| params.get("data-video-id"))
        .cloned()
        .ok_or_else(|| ExtractError::parse("ITV: no playlist link"))?;
    let hmac = params.get("data-video-hmac").map(|h| h.to_uppercase()).unwrap_or_default();
    let headers = [("Accept", "application/vnd.itv.vod.playlist.v2+json"), ("hmac", hmac.as_str())];
    let pl = http.post_json(&playlist_url, &playlist_body(&ptag, &fset), &headers).await.map_err(geo)?;
    let video = &pl["Playlist"]["Video"];
    let base = jstr(video, &["Base"]).unwrap_or_default();
    let mut formats = Vec::new();
    for mf in video["MediaFiles"].as_array().into_iter().flatten() {
        let Some(href) = jstr(mf, &["Href"]) else { continue };
        let href = format!("{base}{href}");
        if href.contains(".m3u8") {
            formats.push(Format::hls("hls", &href));
        } else {
            formats.push(Format::http("http", &href, &crate::extract::util::url_ext(&href).unwrap_or_else(|| "mp4".into())));
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("ITV gave no stream"));
    }
    // Subtitles come with the last featureset that carries out-of-band WebVTT.
    let mut subtitles = std::collections::BTreeMap::new();
    if let Some((st, sf)) = pick_variant(&variants, |a| a.get(2).and_then(|x| x.as_str()) == Some("outband-webvtt")) {
        if let Ok(sp) = http.post_json(&playlist_url, &playlist_body(&st, &sf), &headers).await {
            let subs: Vec<Subtitle> = sp["Playlist"]["Video"]["Subtitles"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|s| jstr(s, &["Href"]))
                .map(|u| Subtitle { ext: crate::extract::util::url_ext(&u).unwrap_or_else(|| "vtt".into()), url: u, name: None })
                .collect();
            if !subs.is_empty() {
                subtitles.insert("en".to_string(), subs);
            }
        }
    }
    let ld = crate::extract::util::json_ld(&page).into_iter().find(|o| o["@type"] == "TVEpisode" || o["@type"] == "VideoObject").unwrap_or_default();
    let thumbnail = params
        .get("data-video-posterframe")
        .map(|t| t.replace("{width}", "1920").replace("{height}", "1080").replace("{quality}", "100").replace("{blur}", "0").replace("{bg}", "false"))
        .or_else(|| meta(&page, &["og:image", "twitter:image"]));
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title: jstr(&ld, &["name"]).or_else(|| meta(&page, &["og:title"])).unwrap_or_else(|| id.to_string()),
        extractor: "itv".into(),
        webpage_url: url.to_string(),
        description: jstr(&ld, &["description"]).or_else(|| meta(&page, &["og:description"])),
        thumbnail,
        formats,
        subtitles,
        ..Default::default()
    }))
}

async fn article(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let (_, page) = http.get_text(url, &[]).await.map_err(geo)?;
    let nd = next_data(&page).ok_or_else(|| ExtractError::unavailable("ITV: no article data in this page"))?;
    let content = nd["props"]["pageProps"]["article"]["body"]["content"].as_array().cloned().unwrap_or_default();
    let entries: Vec<Entry> = content
        .iter()
        .filter(|v| ["name", "type"].iter().any(|k| jstr(&v["data"], &[k]).as_deref() == Some("Brightcove")))
        .filter_map(|v| {
            let d = &v["data"];
            let (vid, acc, player) = (jstr(d, &["id"])?, jstr(d, &["accountId"])?, jstr(d, &["playerId"])?);
            Some(Entry {
                url: format!("http://players.brightcove.net/{acc}/{player}_default/index.html?videoId={vid}"),
                id: Some(vid),
                title: jstr(d, &["title"]),
                ..Default::default()
            })
        })
        .collect();
    if entries.is_empty() {
        return Err(ExtractError::unavailable("ITV: no video in this article"));
    }
    Ok(Extracted::Playlist(Playlist {
        id: id.to_string(),
        title: jstr(&nd, &["props", "pageProps", "article", "title"]).or_else(|| meta(&page, &["og:title"])).unwrap_or_else(|| id.to_string()),
        extractor: "itv:btcc".into(),
        webpage_url: url.to_string(),
        entries,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(cap(HUB_RE, "https://www.itv.com/hub/plebs/2a1873a0002", "").as_deref(), Some("2a1873a0002"));
        assert_eq!(
            cap(ARTICLE_RE, "https://www.itv.com/btcc/articles/btcc-2019-brands-hatch-gp-race-action", "").as_deref(),
            Some("btcc-2019-brands-hatch-gp-race-action")
        );
        assert!(matches("https://www.itv.com/news/2021-10-27/i-have-to-protect-the-country-says-rishi-sunak-as-uk-faces-interest-rate-hike"));
        assert!(!matches("https://www.itv.com/watch/plebs/2a1873"));
    }

    #[test]
    fn variants() {
        let tag = r#"<div id="video" data-video-variants='{"ios":[["mpeg-dash","widevine"],["hls","aes","outband-webvtt"]],"web":[["aes","hls"]]}' data-video-hmac="ab">"#;
        let p = attrs(tag);
        assert_eq!(p["data-video-hmac"], "ab");
        let v: Value = serde_json::from_str(&p["data-video-variants"]).unwrap();
        let (t, f) = pick_variant(&v, |a| {
            let two: Vec<&str> = a.iter().take(2).filter_map(|x| x.as_str()).collect();
            two.contains(&"aes") && two.contains(&"hls")
        })
        .unwrap();
        assert_eq!(t, "web");
        assert_eq!(f, json!(["aes", "hls"]));
        let (t, _) = pick_variant(&v, |a| a.get(2).and_then(|x| x.as_str()) == Some("outband-webvtt")).unwrap();
        assert_eq!(t, "ios");
    }
}
