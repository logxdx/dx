//! Tele 5 (`tele5.de/<section>/<show or film>[/<episode>]`): the site's CMS (`public.aurora.enhanced.live`) lists
//! the page's videos, each played through Warner Bros. Discovery's disco API (realm `dmaxde`, Germany only) with an
//! anonymous token, as yt-dlp's DiscoveryPlus base does.

use super::common::{post_status_json, re};
use crate::extract::util::{date_from_unix, enc, jnum, jstr, unix_from_iso, url_ext};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Thumbnail};
use serde_json::{json, Value};
use std::sync::OnceLock;

const DISCO: &str = "https://eu1-prod.disco-api.com/";
const REALM: &str = "dmaxde";

/// (parent slug, slug a, slug b).
fn slugs(url: &str) -> Option<(String, String, Option<String>)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"^https?://(?:www\.)?tele5\.de/([\w-]+)/([\w-]+)(?:/([\w-]+))?").captures(url)?;
    Some((c[1].to_string(), c[2].to_string(), c.get(3).map(|m| m.as_str().to_string())))
}

pub fn matches(url: &str) -> bool {
    slugs(url).is_some()
}

fn cms_url(parent: &str, a: &str, b: Option<&str>) -> String {
    let base = "include=default&filter%5Benvironment%5D=tele5&v=2";
    match b {
        None => format!("https://public.aurora.enhanced.live/site/page/{a}/?{base}&parent_slug={}", enc(parent)),
        Some(b) => format!("https://public.aurora.enhanced.live/site/shows/{a}/?{base}&filter%5Bvideo.slug%5D={}", enc(b)),
    }
}

fn video_ids(cms: &Value) -> Vec<String> {
    cms["blocks"].as_array().into_iter().flatten().filter_map(|b| jstr(b, &["videoId"])).collect()
}

fn api_error(v: &Value) -> ExtractError {
    let e = &v["errors"][0];
    match jstr(e, &["code"]).as_deref() {
        Some("access.denied.geoblocked") => ExtractError::new("GEO_BLOCKED", "Tele 5: this video plays only in Germany"),
        Some("access.denied.missingpackage" | "invalid.token") => ExtractError::login("Tele 5: this video is only for registered users (pass --cookies)"),
        _ => ExtractError::unavailable(format!("Tele 5: {}", jstr(e, &["detail"]).unwrap_or_else(|| "the video API refused this video".into()))),
    }
}

async fn token(http: &Http) -> Result<String> {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let dev = format!("{:032x}", nanos ^ ((std::process::id() as u128) << 64));
    let (status, v) = super::common::get_json_status(http, &format!("{DISCO}token?realm={REALM}&deviceId={dev}"), &[]).await?;
    match jstr(&v, &["data", "attributes", "token"]) {
        Some(t) => Ok(t),
        None if status >= 500 => Err(ExtractError::new("GEO_BLOCKED", "Tele 5: the video API didn't answer (it serves Germany only)")),
        None => Err(ExtractError::parse("Tele 5: no API token")),
    }
}

async fn video(http: &Http, url: &str, tok: &str, id: &str) -> Result<Media> {
    let auth = format!("Bearer {tok}");
    let params = format!("realm={REALM}");
    let hs = [("Referer", url), ("x-disco-params", params.as_str()), ("x-disco-client", "Alps:HyogaPlayer:0.0.0"), ("Authorization", auth.as_str()), ("Accept", "application/json")];
    let q = "fields%5Bchannel%5D=name&fields%5Bimage%5D=height,src,width&fields%5Bshow%5D=name&fields%5Btag%5D=name&fields%5Bvideo%5D=description,episodeNumber,name,publishStart,seasonNumber,videoDuration&include=images,primaryChannel,show,tags";
    let (status, v) = super::common::get_json_status(http, &format!("{DISCO}content/videos/{id}?{q}"), &hs).await?;
    if status >= 400 || v["data"].is_null() {
        return Err(api_error(&v));
    }
    let vid = jstr(&v, &["data", "id"]).unwrap_or(id.to_string());
    let a = &v["data"]["attributes"];
    let body = json!({"deviceInfo": {"adBlocker": false, "drmSupported": false}, "videoId": vid, "wisteriaProperties": {}});
    let (status, p) = post_status_json(http, &format!("{DISCO}playback/v3/videoPlaybackInfo"), &body, &hs).await?;
    if status >= 400 {
        return Err(api_error(&p));
    }
    let streaming = p["data"]["attributes"]["streaming"].as_array().cloned().unwrap_or_default();
    let mut formats = Vec::new();
    for s in &streaming {
        let Some(u) = jstr(s, &["url"]) else { continue };
        if s["protection"]["drmEnabled"].as_bool() == Some(true) {
            continue;
        }
        let kind = jstr(s, &["type"]).unwrap_or_default();
        formats.push(if kind == "dash" || url_ext(&u).as_deref() == Some("mpd") {
            Format::dash("dash", &u)
        } else if kind == "hls" || url_ext(&u).as_deref() == Some("m3u8") {
            Format::hls("hls", &u)
        } else {
            Format::http(if kind.is_empty() { "http" } else { &kind }, &u, "mp4")
        });
    }
    if formats.is_empty() {
        if !streaming.is_empty() {
            return Err(ExtractError::drm("Tele 5"));
        }
        return Err(ExtractError::unavailable("Tele 5: no stream for this video"));
    }
    let (mut uploader, mut series, mut tags, mut thumbs) = (None, None, Vec::new(), Vec::new());
    for e in v["included"].as_array().into_iter().flatten() {
        let ea = &e["attributes"];
        match jstr(e, &["type"]).as_deref() {
            Some("channel") => uploader = jstr(ea, &["name"]),
            Some("show") => series = jstr(ea, &["name"]),
            Some("tag") => tags.extend(jstr(ea, &["name"])),
            Some("image") => thumbs.extend(jstr(ea, &["src"]).map(|u| Thumbnail { url: u, width: jnum(ea, &["width"]).map(|w| w as u32), height: jnum(ea, &["height"]).map(|h| h as u32) })),
            _ => {}
        }
    }
    let ts = jstr(a, &["publishStart"]).and_then(|t| unix_from_iso(&t));
    Ok(Media {
        id: vid,
        title: jstr(a, &["name"]).map(|t| t.trim().to_string()).unwrap_or(id.to_string()),
        extractor: "Tele5".into(),
        webpage_url: url.into(),
        description: jstr(a, &["description"]).map(|d| d.trim().to_string()).filter(|d| !d.is_empty()),
        duration: jnum(a, &["videoDuration"]).map(|d| d / 1000.0),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        uploader,
        channel: series,
        tags,
        thumbnail: thumbs.first().map(|t| t.url.clone()),
        thumbnails: thumbs,
        formats,
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (parent, a, b) = slugs(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page, item) = super::common::split_item(url);
    let playlist_id = [Some(parent.as_str()), Some(a.as_str()), b.as_deref()].into_iter().flatten().collect::<Vec<_>>().join("-");
    let ids = match item {
        Some(i) => vec![i],
        None => {
            let cms = http.get_json(&cms_url(&parent, &a, b.as_deref()), &[]).await.map_err(|e| match e.code {
                "NOT_FOUND" => ExtractError::unavailable("Tele 5: no such page"),
                _ => e,
            })?;
            video_ids(&cms)
        }
    };
    if ids.is_empty() {
        return Err(ExtractError::unavailable("Tele 5: this page lists no videos (the CMS lists them only for visitors in Germany)"));
    }
    if ids.len() > 1 {
        let entries = ids.iter().map(|i| Entry { url: super::common::item_link(&page, i), id: Some(i.clone()), ..Default::default() }).collect();
        return Ok(Extracted::Playlist(Playlist { id: playlist_id.clone(), title: playlist_id, extractor: "Tele5".into(), webpage_url: page, uploader: None, entries }));
    }
    let tok = token(http).await?;
    video(http, &page, &tok, &ids[0]).await.map(Extracted::Video)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_cms() {
        assert_eq!(slugs("https://tele5.de/mediathek/star-trek-enterprise/vox-sola"), Some(("mediathek".into(), "star-trek-enterprise".into(), Some("vox-sola".into()))));
        assert_eq!(slugs("https://tele5.de/mediathek/schlefaz").unwrap().2, None);
        assert!(!matches("https://tele5.de/"));
        assert_eq!(
            cms_url("mediathek", "star-trek-enterprise", Some("vox-sola")),
            "https://public.aurora.enhanced.live/site/shows/star-trek-enterprise/?include=default&filter%5Benvironment%5D=tele5&v=2&filter%5Bvideo.slug%5D=vox-sola"
        );
        assert_eq!(video_ids(&json!({"blocks": [{"type": "x"}, {"videoId": "4140114"}]})), vec!["4140114".to_string()]);
    }
}
