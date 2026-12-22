//! Steam store pages (`store.steampowered.com/app/<id>`): the game's trailers, from the page's highlight carousel
//! (`data-props`), each with an HLS and DASH (H.264, AV1) manifest. A page with several trailers is a playlist; one
//! trailer is `.../app/<id>/#dx-trailer=<movie id>`. The age gate is passed with the cookies the store's own form sets.

use crate::extract::util::{html_unescape, host, jstr, meta, path_parts};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Thumbnail};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

const TRAILER: &str = "#dx-trailer=";
const AGE_COOKIES: &str = "wants_mature_content=1; birthtime=946652401; lastagecheckage=1-January-2000";

/// (app id, trailer movie id).
fn app_ref(url: &str) -> Option<(String, Option<String>)> {
    if host(url) != "store.steampowered.com" {
        return None;
    }
    let p = path_parts(url);
    let rest = if p.first().map(String::as_str) == Some("agecheck") { &p[1..] } else { &p[..] };
    match rest {
        [app, id, ..] if app == "app" && !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) => {
            let movie = url.split_once(TRAILER).map(|(_, m)| m.to_string()).filter(|m| !m.is_empty());
            Some((id.clone(), movie))
        }
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    app_ref(url).is_some()
}

fn carousel(html: &str) -> Option<Value> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"(?s)<div[^>]*class="gamehighlight_desktopcarousel"[^>]*>"#).expect("valid regex"));
    static PROPS: OnceLock<Regex> = OnceLock::new();
    let props = PROPS.get_or_init(|| Regex::new(r#"data-props="([^"]*)""#).expect("valid regex"));
    let tag = re.find(html)?.as_str();
    serde_json::from_str(&html_unescape(&props.captures(tag)?[1])).ok()
}

/// The trailer's movie id: the number its stats link and manifests are filed under.
fn movie_id(t: &Value) -> Option<String> {
    let from_stats = jstr(t, &["statsURL"]).and_then(|s| s.trim_end_matches('/').rsplit('/').next().map(str::to_string));
    from_stats.filter(|s| s.bytes().all(|b| b.is_ascii_digit()) && !s.is_empty()).or_else(|| jstr(t, &["id"]))
}

fn formats_of(t: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    if let Some(h) = jstr(t, &["hlsManifest"]) {
        out.push(Format::hls("hls", &h));
    }
    for d in t["dashManifests"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        let name = d.rsplit('/').next().unwrap_or("dash").split(['.', '?']).next().unwrap_or("dash").to_string();
        let mut f = Format::dash(&name, d);
        // AV1 plays in fewer players than H.264.
        if name.contains("av1") {
            f.preference = Some(-1);
        }
        out.push(f);
    }
    out
}

fn media_of(app: &str, app_name: &str, n: usize, t: &Value) -> Media {
    let movie = movie_id(t).unwrap_or_else(|| n.to_string());
    let thumbs: Vec<Thumbnail> = ["thumbnail", "poster"]
        .iter()
        .filter_map(|k| jstr(t, &[k]))
        .map(|url| Thumbnail { url, width: None, height: None })
        .collect();
    Media {
        id: format!("{app}-{movie}"),
        title: format!("{app_name} trailer {n}"),
        extractor: "steam".into(),
        webpage_url: format!("https://store.steampowered.com/app/{app}/{TRAILER}{movie}"),
        uploader: None,
        thumbnail: thumbs.last().map(|t| t.url.clone()),
        thumbnails: thumbs,
        formats: formats_of(t),
        ..Default::default()
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (app, want) = app_ref(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let page = format!("https://store.steampowered.com/app/{app}/");
    let cookie = match http.cookie_header(&page) {
        Some(c) => format!("{c}; {AGE_COOKIES}"),
        None => AGE_COOKIES.to_string(),
    };
    let (landed, html) = http.get_text(&page, &[("Cookie", &cookie)]).await?;
    if !landed.contains(&format!("/app/{app}")) {
        return Err(ExtractError::unavailable(format!("Steam: app {app} has no store page (sent to {landed})")));
    }
    let props = carousel(&html).ok_or_else(|| ExtractError::unavailable(format!("Steam: app {app} has no trailers")))?;
    let app_name = jstr(&props, &["appName"])
        .map(|n| html_unescape(&n))
        .or_else(|| meta(&html, &["og:title"]))
        .unwrap_or_else(|| format!("Steam app {app}"));
    let trailers: Vec<&Value> = props["trailers"].as_array().into_iter().flatten().filter(|t| !formats_of(t).is_empty()).collect();
    if trailers.is_empty() {
        return Err(ExtractError::unavailable(format!("Steam: {app_name} has no trailers")));
    }
    if let Some(m) = want {
        let (n, t) = trailers
            .iter()
            .enumerate()
            .find(|(_, t)| movie_id(t).as_deref() == Some(m.as_str()))
            .ok_or_else(|| ExtractError::unavailable(format!("Steam: {app_name} has no trailer {m}")))?;
        return Ok(Extracted::Video(media_of(&app, &app_name, n + 1, t)));
    }
    if trailers.len() == 1 {
        return Ok(Extracted::Video(media_of(&app, &app_name, 1, trailers[0])));
    }
    Ok(Extracted::Playlist(Playlist {
        id: app.clone(),
        title: app_name.clone(),
        extractor: "steam".into(),
        webpage_url: page,
        uploader: None,
        entries: trailers
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let m = media_of(&app, &app_name, i + 1, t);
                Entry { url: m.webpage_url, id: Some(m.id), title: Some(m.title), duration: None, uploader: None }
            })
            .collect(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(app_ref("https://store.steampowered.com/app/105600"), Some(("105600".into(), None)));
        assert_eq!(app_ref("https://store.steampowered.com/app/271590/Grand_Theft_Auto_V/"), Some(("271590".into(), None)));
        assert_eq!(app_ref("https://store.steampowered.com/agecheck/app/271590/"), Some(("271590".into(), None)));
        assert_eq!(app_ref("https://store.steampowered.com/app/105600/#dx-trailer=284912"), Some(("105600".into(), Some("284912".into()))));
        assert_eq!(app_ref("https://store.steampowered.com/sub/12345/"), None);
        assert_eq!(app_ref("https://steamcommunity.com/app/105600"), None);
    }

    #[test]
    fn reads_carousel() {
        let html = r#"<div class="gamehighlight_desktopcarousel" data-featuretarget="x" data-props="{&quot;appName&quot;:&quot;Terraria&quot;,&quot;trailers&quot;:[{&quot;id&quot;:1,&quot;statsURL&quot;:&quot;https://store.steampowered.com/app/trailerstats/105600/1114648825&quot;,&quot;hlsManifest&quot;:&quot;https://v/hls_264_master.m3u8&quot;,&quot;dashManifests&quot;:[&quot;https://v/dash_av1.mpd?t=1&quot;,&quot;https://v/dash_h264.mpd?t=1&quot;]}]}"></div>"#;
        let p = carousel(html).unwrap();
        assert_eq!(p["appName"], "Terraria");
        let t = &p["trailers"][0];
        assert_eq!(movie_id(t).as_deref(), Some("1114648825"));
        let f = formats_of(t);
        assert_eq!(f.iter().map(|f| f.format_id.as_str()).collect::<Vec<_>>(), ["hls", "dash_av1", "dash_h264"]);
        let m = media_of("105600", "Terraria", 1, t);
        assert_eq!(m.webpage_url, "https://store.steampowered.com/app/105600/#dx-trailer=1114648825");
        assert_eq!(app_ref(&m.webpage_url).unwrap().1.as_deref(), Some("1114648825"));
    }
}
