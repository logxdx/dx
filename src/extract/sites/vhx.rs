//! Vimeo OTT (formerly VHX): the embed player (`embed.vhx.tv/videos/<id>`) and a site's public video pages
//! (`<site>.vhx.tv/videos/<slug>`, `.../packages/<pkg>/videos/<slug>`). The embed page's `OTTData` names a Vimeo
//! player config with a short-lived token; its HLS/DASH streams and text tracks are read the way the Vimeo extractor
//! reads them. Free and trailer videos play for anyone; paid ones need a subscriber's cookies (LOGIN_REQUIRED), and
//! DRM-protected ones answer DRM_PROTECTED. Custom-domain OTT sites embed `embed.vhx.tv`, which `generic` sends here.

use crate::extract::util::{base64_decode, host, html_unescape, json_after, jnum, jstr, path_parts, smuggle_referer, unsmuggle_referer};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle, Thumbnail};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

pub fn matches(url: &str) -> bool {
    embed_id(url).is_some() || site_page(url)
}

fn embed_id(url: &str) -> Option<String> {
    if host(url) != "embed.vhx.tv" {
        return None;
    }
    let p = path_parts(url);
    (p.first().map(String::as_str) == Some("videos")).then(|| p.get(1).cloned()).flatten().filter(|i| i.chars().all(|c| c.is_ascii_digit()))
}

/// A video page on a `*.vhx.tv` site.
fn site_page(url: &str) -> bool {
    let h = host(url);
    if !h.ends_with(".vhx.tv") || h == "embed.vhx.tv" || h == "api.vhx.tv" {
        return false;
    }
    let p = path_parts(url);
    p.len() >= 2 && p[p.len() - 2] == "videos"
}

/// The embed iframe in a site's video page.
fn embed_in_page(html: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"https?://embed\.vhx\.tv/videos/\d+[^"'\s<>]*"#).unwrap());
    re.find(html).map(|m| html_unescape(m.as_str()))
}

/// The Vimeo player config's formats and text tracks.
fn parse_config(config: &Value) -> (Vec<Format>, BTreeMap<String, Vec<Subtitle>>) {
    let files = &config["request"]["files"];
    let mut formats = Vec::new();
    for kind in ["hls", "dash"] {
        let cdns = &files[kind]["cdns"];
        let pick = jstr(&files[kind], &["default_cdn"])
            .and_then(|d| jstr(cdns, &[&d, "url"]))
            .or_else(|| cdns.as_object().and_then(|m| m.values().find_map(|c| jstr(c, &["url"]))));
        if let Some(u) = pick {
            if kind == "hls" {
                formats.push(Format::hls("hls", &u));
            } else if formats.is_empty() {
                formats.push(Format::dash("dash", &u.replace("/master.json", "/master.mpd").replace("/playlist.json", "/playlist.mpd")));
            }
        }
    }
    for p in files["progressive"].as_array().into_iter().flatten() {
        let Some(u) = jstr(p, &["url"]) else { continue };
        let mut f = Format::http(&format!("http-{}", jstr(p, &["quality"]).unwrap_or_default()), &u, "mp4");
        f.width = jnum(p, &["width"]).map(|x| x as u32);
        f.height = jnum(p, &["height"]).map(|x| x as u32);
        f.fps = jnum(p, &["fps"]);
        formats.push(f);
    }
    let mut subs: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for t in config["request"]["text_tracks"].as_array().into_iter().flatten() {
        let (Some(lang), Some(u)) = (jstr(t, &["lang"]), jstr(t, &["url"])) else { continue };
        let u = if u.starts_with('/') { format!("https://player.vimeo.com{u}") } else { u };
        subs.entry(lang).or_default().push(Subtitle { url: u, ext: "vtt".into(), name: jstr(t, &["label"]) });
    }
    (formats, subs)
}

/// Whether the config link's token says the video is DRM-protected.
fn token_says_drm(config_url: &str) -> bool {
    crate::extract::util::query_param(config_url, "token")
        .and_then(|t| t.split('.').nth(1).and_then(base64_decode))
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .and_then(|v| v.get("drm").and_then(Value::as_bool))
        .unwrap_or(false)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (url, embedder) = unsmuggle_referer(url);
    if embed_id(&url).is_none() {
        // A site's own video page: its embed, with the page as Referer.
        let (page_url, html) = http.get_text(&url, &[]).await?;
        return match embed_in_page(&html) {
            Some(e) => Ok(Extracted::Url { url: smuggle_referer(&e, &page_url) }),
            None => Err(ExtractError::login("Vimeo OTT: this video is for subscribers only (pass --cookies)")),
        };
    }
    let id = embed_id(&url).unwrap_or_default();
    let referer = embedder.unwrap_or_else(|| "https://embed.vhx.tv/".into());
    let (_, html) = http.get_text(&url, &[("Referer", &referer)]).await?;
    let ott = json_after(&html, "OTTData").ok_or_else(|| ExtractError::parse("Vimeo OTT: no OTTData in the player"))?;
    let Some(config_url) = jstr(&ott, &["config_url"]) else {
        return Err(ExtractError::login("Vimeo OTT: this video is for subscribers only (pass --cookies)"));
    };
    if token_says_drm(&config_url) {
        return Err(ExtractError::drm("Vimeo OTT"));
    }
    let config = http.get_json(&config_url, &[("Referer", "https://embed.vhx.tv/")]).await?;
    let (formats, subtitles) = parse_config(&config);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Vimeo OTT: the player has no stream for this video"));
    }
    let video = &config["video"];
    let thumbnails: Vec<Thumbnail> = video["thumbs"]
        .as_object()
        .map(|m| {
            let mut v: Vec<Thumbnail> = m
                .iter()
                .filter(|(k, _)| k.chars().all(|c| c.is_ascii_digit()))
                .filter_map(|(k, u)| Some(Thumbnail { url: u.as_str()?.to_string(), width: k.parse().ok(), height: None }))
                .collect();
            v.sort_by_key(|t| t.width.unwrap_or(0));
            v
        })
        .unwrap_or_default();
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(&ott, &["video", "title"]).or_else(|| jstr(video, &["title"])).unwrap_or_else(|| id.clone()),
        extractor: "vhx:embed".into(),
        webpage_url: jstr(&ott, &["video", "url"]).unwrap_or_else(|| format!("https://embed.vhx.tv/videos/{id}")),
        uploader: jstr(&ott, &["site", "subdomain"]).or_else(|| jstr(video, &["owner", "name"])),
        duration: jnum(&ott, &["video", "duration"]).or_else(|| jnum(video, &["duration"])),
        is_live: (ott["video"]["is_live_video"].as_bool() == Some(true)).then_some(true),
        thumbnail: thumbnails.last().map(|t| t.url.clone()),
        thumbnails,
        formats,
        subtitles,
        http_headers: [("Referer".to_string(), "https://player.vimeo.com/".to_string())].into(),
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links_and_config() {
        assert_eq!(embed_id("https://embed.vhx.tv/videos/2251259?api=1&autoplay=1").as_deref(), Some("2251259"));
        assert!(matches("https://demo.vhx.tv/packages/behind-the-scenes-with-sasha/videos/hard-work"));
        assert!(matches("https://demo.vhx.tv/videos/hard-work"));
        assert!(!matches("https://demo.vhx.tv/"));
        assert!(!matches("https://www.vhx.tv/pricing"));
        let html = r#"<iframe src="https://embed.vhx.tv/videos/2251259?api=1&amp;autoplay=1&amp;vimeo=1"></iframe>"#;
        assert_eq!(embed_in_page(html).as_deref(), Some("https://embed.vhx.tv/videos/2251259?api=1&autoplay=1&vimeo=1"));
        let c = json!({"request":{"files":{"hls":{"default_cdn":"a","cdns":{"a":{"url":"https://v/m.m3u8"}}},
            "dash":{"cdns":{"a":{"url":"https://v/playlist.json"}}}},"text_tracks":[{"lang":"en","url":"/texttrack/1.vtt","label":"English"}]}});
        let (f, s) = parse_config(&c);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].url, "https://v/m.m3u8");
        assert_eq!(s["en"][0].url, "https://player.vimeo.com/texttrack/1.vtt");
        // {"drm":true}
        assert!(token_says_drm("https://player.vimeo.com/video/1/config?token=eyJhbGciOiJIUzI1NiJ9.eyJkcm0iOnRydWV9.sig"));
        assert!(!token_says_drm("https://player.vimeo.com/video/1/config?token=eyJhbGciOiJIUzI1NiJ9.eyJkcm0iOmZhbHNlfQ.sig"));
    }
}
