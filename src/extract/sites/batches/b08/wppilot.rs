//! WP Pilot (Polish live TV, `pilot.wp.pl/tv/#<slug>`, `wppilot:<id or slug>`) and its channel list
//! (`pilot.wp.pl/`, `pilot.wp.pl/tv/`, `wppilot:`). The channel list comes from the site's Gatsby page data; a
//! channel's live HLS from the channel API (as a guest, or signed in with `--cookies`). Poland only.

use super::common::{cap, is_match, search};
use crate::extract::util::jstr;
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Thumbnail};
use serde_json::{json, Value};

const CHANNEL_RE: &str = r"^(?:https?://pilot\.wp\.pl/tv/?#|wppilot:)([a-z\d-]+)$";
const LIST_RE: &str = r"^(?:https?://pilot\.wp\.pl/(?:tv/?)?(?:\?[^#]*)?#?|wppilot:)$";
const HEADERS: [(&str, &str); 2] = [("Content-Type", "application/json; charset=UTF-8"), ("Referer", "https://pilot.wp.pl/tv/")];

pub fn matches(url: &str) -> bool {
    is_match(CHANNEL_RE, url) || is_match(LIST_RE, url)
}

/// The channel nodes of the site's static queries (`allChannels`).
async fn channel_list(http: &Http) -> Result<Vec<Value>> {
    let mut bases = vec!["https://pilot.wp.pl/page-data".to_string()];
    if let Ok((_, page)) = http.get_text("https://pilot.wp.pl/tv/", &[]).await {
        if let Some(b) = search(&page, &[r#"<script src="(https://wp-pilot-gatsby\.[\w.]+/v[\d.-]+/desktop)"#]) {
            bases.push(format!("{b}/page-data"));
        }
    }
    for base in bases {
        let Ok(pd) = http.get_json(&format!("{base}/tv/page-data.json"), &[]).await else { continue };
        for h in pd["staticQueryHashes"].as_array().into_iter().flatten().filter_map(|h| h.as_str()) {
            let Ok(q) = http.get_json(&format!("{base}/sq/d/{h}.json"), &[]).await else { continue };
            if let Some(nodes) = q["data"]["allChannels"]["nodes"].as_array() {
                return Ok(nodes.clone());
            }
        }
    }
    Err(ExtractError::parse("WP Pilot: unable to find the channel list"))
}

fn thumbnails(chan: &Value) -> Vec<Thumbnail> {
    let mut out = Vec::new();
    for k in ["thumbnail", "thumbnail_mobile"] {
        if let Some(u) = jstr(chan, &[k]) {
            out.push(Thumbnail { url: u, ..Default::default() });
        }
    }
    // `icon` is a URL, or (today) a {light, dark} pair.
    if let Some(u) = jstr(chan, &["icon"]).or_else(|| jstr(chan, &["icon", "dark"])) {
        out.push(Thumbnail { url: u, ..Default::default() });
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let list = channel_list(http).await?;
    let Some(key) = cap(CHANNEL_RE, url, "") else {
        return Ok(Extracted::Playlist(Playlist {
            id: "wppilot".into(),
            title: "WP Pilot".into(),
            extractor: "wppilot:channels".into(),
            webpage_url: "https://pilot.wp.pl/tv/".into(),
            entries: list
                .iter()
                .filter_map(|c| Some(Entry { url: format!("wppilot:{}", jstr(c, &["id"])?), id: jstr(c, &["id"]), title: jstr(c, &["name"]), ..Default::default() }))
                .collect(),
            ..Default::default()
        }));
    };
    let field = if key.chars().all(|c| c.is_ascii_digit()) { "id" } else { "slug" };
    let chan = list.iter().find(|c| jstr(c, &[field]).as_deref() == Some(key.as_str())).ok_or_else(|| ExtractError::unavailable("WP Pilot: channel not found"))?;
    let id = jstr(chan, &["id"]).unwrap_or_default();
    // A signed-in session (`netviapisessid` not starting with "g:", which marks guests) uses the full API.
    let signed_in = super::common::cookie(http, "https://pilot.wp.pl/", "netviapisessid").is_some_and(|v| !v.starts_with("g:"));
    let api = if signed_in {
        format!("https://pilot.wp.pl/api/v1/channel/{id}?device_type=web")
    } else {
        format!("https://pilot.wp.pl/api/v1/guest/channel/{id}?device_type=web")
    };
    let mut v = Value::Null;
    for _ in 0..2 {
        let (_, body) = http.get_json_status(&api, &HEADERS).await?;
        v = body;
        // Another stream session is open: close it and ask again.
        if let Some(token) = jstr(&v, &["_meta", "error", "info", "stream_token"]) {
            let close = http
                .post_json("https://pilot.wp.pl/api/v1/channels/close", &json!({"channelId": id, "t": token}), &HEADERS[1..])
                .await
                .unwrap_or_default();
            if jstr(&close, &["data", "status"]).as_deref() == Some("ok") {
                continue;
            }
        }
        break;
    }
    if let Some(err) = jstr(&v, &["_meta", "error", "name"]) {
        return Err(match err.as_str() {
            "guest_channel_not_accessible" => ExtractError::new(
                "GEO_BLOCKED",
                "WP Pilot: this channel is not open to guests here (WP Pilot serves Poland; an account via --cookies may help)",
            ),
            other if other.contains("outside") => {
                ExtractError::new("GEO_BLOCKED", format!("WP Pilot: not available here ({other}; WP Pilot serves Poland / the EU)"))
            }
            "not_authorized" | "login_required" => ExtractError::login("WP Pilot: sign-in required (use --cookies)"),
            other => ExtractError::unavailable(format!("WP Pilot: {other}")),
        });
    }
    let mut formats = Vec::new();
    let mut drm = false;
    for s in v["data"]["stream_channel"]["streams"].as_array().into_iter().flatten() {
        let ty = jstr(s, &["type"]).unwrap_or_default();
        let urls: Vec<String> = match &s["url"] {
            Value::Array(a) => a.iter().filter_map(|u| u.as_str().map(str::to_string)).collect(),
            Value::String(u) => vec![u.clone()],
            _ => Vec::new(),
        };
        if ty == "hls@live:abr" {
            if let Some(u) = urls.first() {
                formats.push(Format::hls("hls", u));
            }
        } else if ty.contains("drm") {
            drm = true;
        }
    }
    if formats.is_empty() {
        return Err(if drm { ExtractError::drm("WP Pilot") } else { ExtractError::unavailable("WP Pilot gave no HLS stream") });
    }
    let thumbs = thumbnails(chan);
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(chan, &["name"]).unwrap_or(id),
        extractor: "wppilot".into(),
        webpage_url: url.to_string(),
        is_live: Some(true),
        thumbnail: thumbs.first().map(|t| t.url.clone()),
        thumbnails: thumbs,
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(cap(CHANNEL_RE, "https://pilot.wp.pl/tv/#telewizja-wp-hd", "").as_deref(), Some("telewizja-wp-hd"));
        assert_eq!(cap(CHANNEL_RE, "wppilot:9", "").as_deref(), Some("9"));
        assert!(is_match(LIST_RE, "https://pilot.wp.pl/"));
        assert!(is_match(LIST_RE, "https://pilot.wp.pl/tv/"));
        assert!(is_match(LIST_RE, "wppilot:"));
        assert!(!matches("https://pilot.wp.pl/tv/epg"));
        assert!(!matches("https://www.wp.pl/"));
    }

    #[test]
    fn icons() {
        let c = json!({"thumbnail": "a", "icon": {"light": "l", "dark": "d"}});
        assert_eq!(thumbnails(&c).iter().map(|t| t.url.as_str()).collect::<Vec<_>>(), vec!["a", "d"]);
    }
}
