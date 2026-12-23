//! TV Nova (Czech): the media player embed (`media.cms.nova.cz/embed/<id>`, `mediatn.cms.nova.cz/embed/<id>`), whose
//! page carries the player config (`player: {...}`, or the older `replacePlaceholders({...})` with `tracks`), and the
//! group's sites (`tn.nova.cz`, `tv.nova.cz`, `novaplus`, `fanda`, `krasna`, `doma`, `prask`, `vymena`), which embed
//! that player or name a media id for `api.nova.cz`'s player config. DRM-only videos answer DRM_PROTECTED. The sites sit
//! behind Cloudflare's challenge, which dx answers with BLOCKED.

use crate::extract::util::{html_unescape, json_at, jnum, jstr, meta, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

fn embed_id(url: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^https?://media(?:tn)?\.cms\.nova\.cz/embed/([^/?#&]+)").unwrap());
    re.captures(url).map(|c| c[1].to_string())
}

/// (site, display id) of a group site's page.
fn site_page(url: &str) -> Option<(String, String)> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"^https?://(?:[^./]+\.)?(tv(?:noviny)?|tn|novaplus|vymena|fanda|krasna|doma|prask)\.nova\.cz/(?:[^/]+/)+([^/]+?)(?:\.html|/|$)").unwrap()
    });
    let c = re.captures(url)?;
    Some((c[1].to_string(), c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    embed_id(url).is_some() || site_page(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(id) = embed_id(url) {
        return embed(http, url, &id).await;
    }
    let (site, display) = site_page(url).ok_or_else(|| ExtractError::unsupported(url))?;
    site_extract(http, url, &site, &display).await
}

/// Adds the formats of one source entry (or list of them); returns whether one was DRM-only.
fn add_sources(v: &Value, kind: &str, out: &mut Vec<Format>) -> bool {
    let list: Vec<&Value> = match v {
        Value::Array(a) => a.iter().collect(),
        other => vec![other],
    };
    let mut drm = false;
    for s in list {
        if !s.is_object() {
            continue;
        }
        if jstr(s, &["drm", "keySystem"]).is_some() || s["drm"].as_object().is_some_and(|o| !o.is_empty()) {
            drm = true;
            continue;
        }
        let Some(src) = jstr(s, &["src"]).map(|u| html_unescape(&u)).filter(|u| u.starts_with("http") || u.starts_with("//")) else { continue };
        let src = if src.starts_with("//") { format!("https:{src}") } else { src };
        let ty = jstr(s, &["type"]).unwrap_or_default();
        let ext = url_ext(&src).unwrap_or_default();
        let n = out.len();
        if ty == "application/x-mpegURL" || kind == "HLS" || ext == "m3u8" {
            out.push(Format::hls(&format!("hls-{n}"), &src));
        } else if ty == "application/dash+xml" || kind == "DASH" || ext == "mpd" {
            out.push(Format::dash(&format!("dash-{n}"), &src));
        } else {
            out.push(Format::http(&format!("http-{n}"), &src, if ext.is_empty() { "mp4" } else { &ext }));
        }
    }
    drm
}

/// The embed page's formats, whether any were DRM-only, and the duration.
fn embed_formats(html: &str) -> (Vec<Format>, bool, Option<f64>) {
    let mut formats = Vec::new();
    let mut drm = false;
    let mut duration = None;
    static PLAYER: OnceLock<Regex> = OnceLock::new();
    let player_re = PLAYER.get_or_init(|| Regex::new(r"\bplayer:\s*").unwrap());
    if let Some(player) = player_re.find(html).and_then(|m| json_at(html, m.end())) {
        for src in player["lib"]["source"]["sources"].as_array().into_iter().flatten() {
            drm |= add_sources(src, "", &mut formats);
        }
        duration = jnum(&player, &["sourceInfo", "duration"]);
    }
    if formats.is_empty() && !drm {
        // The player used before August 2023: `replacePlaceholders({... "tracks": {"HLS": [...], ...}})`.
        static OLD: OnceLock<Regex> = OnceLock::new();
        let old = OLD.get_or_init(|| Regex::new(r"(?:replacePlaceholders|processAdTagModifier)\s*\(\s*").unwrap());
        let player = old
            .find_iter(html)
            .filter_map(|m| json_at(html, m.end()))
            .find(|v| v["tracks"].is_object())
            .or_else(|| {
                static INIT: OnceLock<Regex> = OnceLock::new();
                let init = INIT.get_or_init(|| Regex::new(r"Player\.init\s*\([^,]+,(?:\s*\w+\s*\?)?\s*").unwrap());
                init.find(html).and_then(|m| json_at(html, m.end())).filter(|v| v["tracks"].is_object())
            });
        if let Some(p) = player {
            for (kind, list) in p["tracks"].as_object().into_iter().flatten() {
                drm |= add_sources(list, kind, &mut formats);
            }
            duration = duration.or_else(|| jnum(&p, &["duration"]));
        }
    }
    (formats, drm, duration)
}

fn embed_title(html: &str) -> Option<String> {
    if let Some(t) = meta(html, &["og:title"]) {
        return Some(t);
    }
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"<value>([^<]+)|videoTitle\s*:\s*["']([^"']+)["']"#).unwrap());
    re.captures(html).map(|c| html_unescape(c.get(1).or(c.get(2)).unwrap().as_str()))
}

async fn embed(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let (_, html) = http.get_text(url, &[]).await?;
    let (formats, drm, duration) = embed_formats(&html);
    if formats.is_empty() {
        return Err(if drm { ExtractError::drm("TV Nova") } else { ExtractError::unavailable("TV Nova: the player gave no streams") });
    }
    static DUR: OnceLock<Regex> = OnceLock::new();
    let dur_re = DUR.get_or_init(|| Regex::new(r"videoDuration\s*:\s*(\d+)").unwrap());
    let duration = dur_re.captures(&html).and_then(|c| c[1].parse().ok()).or(duration);
    static POSTER: OnceLock<Regex> = OnceLock::new();
    let poster_re = POSTER.get_or_init(|| Regex::new(r#"poster\s*:\s*["']([^"']+)["']"#).unwrap());
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title: embed_title(&html).unwrap_or_else(|| id.to_string()),
        extractor: "NovaEmbed".into(),
        webpage_url: url.to_string(),
        thumbnail: meta(&html, &["og:image"]).or_else(|| poster_re.captures(&html).map(|c| c[1].to_string())),
        duration,
        formats,
        ..Default::default()
    }))
}

fn iframe_embed(html: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"<iframe[^>]+\bsrc=["'](?:https?:)?//media(?:tn)?\.cms\.nova\.cz/embed/([^/?#&"']+)"#).unwrap());
    re.captures(html).map(|c| c[1].to_string())
}

fn media_id(html: &str) -> Option<String> {
    static RES: OnceLock<Vec<Regex>> = OnceLock::new();
    let res = RES.get_or_init(|| {
        [r"(?:media|video_id)\s*:\s*'(\d+)'", r"media=(\d+)", r#"id="article_video_(\d+)""#, r#"id="player_(\d+)""#]
            .iter()
            .map(|p| Regex::new(p).unwrap())
            .collect()
    });
    res.iter().find_map(|r| r.captures(html).map(|c| c[1].to_string()))
}

fn site_id(html: &str, site: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"site=(\d+)").unwrap());
    if let Some(c) = re.captures(html) {
        return c[1].to_string();
    }
    match site {
        "fanda" | "tn" | "doma" => "30".into(),
        _ => "23000".into(),
    }
}

async fn site_extract(http: &Http, url: &str, site: &str, display: &str) -> Result<Extracted> {
    let (_, html) = http.get_text(url, &[]).await?;
    if let Some(id) = iframe_embed(&html) {
        return Ok(Extracted::Url { url: format!("https://media.cms.nova.cz/embed/{id}") });
    }
    let id = media_id(&html).ok_or_else(|| ExtractError::unavailable("TV Nova: no video on this page"))?;
    static CONFIG: OnceLock<Regex> = OnceLock::new();
    let config_re = CONFIG.get_or_init(|| Regex::new(r#"src="(https?://(?:tn|api)\.nova\.cz/bin/player/videojs/config\.php\?[^"]+)""#).unwrap());
    let config_url = config_re
        .captures(&html)
        .map(|c| html_unescape(&c[1]))
        .unwrap_or_else(|| format!("https://api.nova.cz/bin/player/videojs/config.php?site={}&media={id}&quality=3&version=1", site_id(&html, site)));
    let (_, text) = http.get_text(&config_url, &[("Referer", url)]).await?;
    let config = text
        .find('{')
        .zip(text.rfind('}'))
        .and_then(|(a, b)| serde_json::from_str::<Value>(&text[a..=b]).ok())
        .ok_or_else(|| ExtractError::parse("TV Nova: unreadable player config"))?;
    let src = jstr(&config, &["mediafile", "src"]).ok_or_else(|| ExtractError::unavailable("TV Nova: the player config has no media file"))?;
    if src.starts_with("rtmp") {
        return Err(ExtractError::unavailable("TV Nova: this video is only offered over RTMP, which dx doesn't download"));
    }
    let ext = url_ext(&src).unwrap_or_else(|| "mp4".into());
    let format = if ext == "m3u8" { Format::hls("hls", &src) } else { Format::http("http", &src, &ext) };
    let upload_date = if site == "novaplus" {
        static D: OnceLock<Regex> = OnceLock::new();
        D.get_or_init(|| Regex::new(r"(\d{1,2})-(\d{1,2})-(\d{4})$").unwrap())
            .captures(display)
            .map(|c| format!("{}{:0>2}{:0>2}", &c[3], &c[2], &c[1]))
    } else {
        None
    };
    Ok(Extracted::Video(Media {
        id,
        title: jstr(&config, &["mediafile", "meta", "title"]).or_else(|| meta(&html, &["og:title"])).unwrap_or_else(|| display.to_string()),
        extractor: "Nova".into(),
        webpage_url: url.to_string(),
        description: meta(&html, &["og:description"]),
        thumbnail: jstr(&config, &["poster"]),
        upload_date,
        formats: vec![format],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(embed_id("https://media.cms.nova.cz/embed/8o0n0r?autoplay=1").as_deref(), Some("8o0n0r"));
        assert_eq!(embed_id("https://mediatn.cms.nova.cz/embed/EU5ELEsmOHt?autoplay=1").as_deref(), Some("EU5ELEsmOHt"));
        assert_eq!(
            site_page("http://tn.nova.cz/clanek/tajemstvi-ukryte-v-podzemi-specialni-nemocnice-v-prazske-krci.html#player_13260"),
            Some(("tn".into(), "tajemstvi-ukryte-v-podzemi-specialni-nemocnice-v-prazske-krci".into()))
        );
        assert_eq!(site_page("https://novaplus.nova.cz/porad/ulice/epizoda/18760-2180-dil").map(|x| x.1), Some("18760-2180-dil".into()));
        assert!(matches("http://sport.tn.nova.cz/clanek/sport/hokej/nhl/zivot-jde-dal-hodnotil-po-vyrazeni-z-playoff-jiri-sekac.html"));
        assert!(matches("http://prask.nova.cz/clanek/novinky/co-si-na-sobe-nase-hvezdy-nechaly-pojistit.html"));
        assert!(matches("http://tv.nova.cz/clanek/novinky/zivot-je-zivot-bondovsky-trailer.html"));
        assert!(!matches("https://www.nova.cz/"));
        assert!(!matches("https://example.com/embed/x"));
    }

    #[test]
    fn player_config() {
        let html = r#"<script>var x = { player: {"lib":{"source":{"sources":[
            {"src":"https://cdn.nova.cz/a/playlist.m3u8","type":"application/x-mpegURL"},
            {"src":"https://cdn.nova.cz/a/manifest.mpd","type":"application/dash+xml","drm":{"keySystem":"com.widevine.alpha"}}]}},
            "sourceInfo":{"duration":95}};</script><meta property="og:title" content="Borhyová oslavila 60?">"#;
        let (f, drm, d) = embed_formats(html);
        assert_eq!(f.len(), 1);
        assert!(drm);
        assert_eq!(d, Some(95.0));
        assert_eq!(embed_title(html).as_deref(), Some("Borhyová oslavila 60?"));
        let drm_only = r#"player: {"lib":{"source":{"sources":[{"src":"https://x/m.mpd","drm":{"keySystem":"w"}}]}}};</script>"#;
        let (f, drm, _) = embed_formats(drm_only);
        assert!(f.is_empty() && drm);
        let old = r#"Player.init('x', {"tracks":{"HLS":[{"src":"https://cdn.nova.cz/b/index.m3u8"}],"MP4":[{"src":"https://cdn.nova.cz/b.mp4"}]},"duration":"120"}, {});"#;
        let (f, _, _) = embed_formats(old);
        assert_eq!(f.len(), 2);
    }

    #[test]
    fn site_pages() {
        assert_eq!(iframe_embed(r#"<iframe width="1" src="//media.cms.nova.cz/embed/8o0n0r?autoplay=1"></iframe>"#).as_deref(), Some("8o0n0r"));
        assert_eq!(media_id("var p = {media: '1753621'}").as_deref(), Some("1753621"));
        assert_eq!(media_id(r#"<div id="player_13260">"#).as_deref(), Some("13260"));
        assert_eq!(site_id("", "tn"), "30");
        assert_eq!(site_id("x?site=5&y", "tn"), "5");
        assert_eq!(site_id("", "novaplus"), "23000");
    }
}
