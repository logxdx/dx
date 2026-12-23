//! MySpass (`myspass.de/.../<id>/`, `myspass.de/folge/<format>/<slug>/<id>`): yt-dlp's XML metadata endpoint is gone
//! with the old site. Today's Next.js site reads its catalogue from a Strapi API (`cms-myspass.vanilla-ott.com`) with
//! the anonymous bearer token its web app ships in `_app-*.js` (read from there at run time), and plays HLS from its
//! CDN, whose host the same bundle names.

use super::common::search;
use crate::extract::util::{jnum, jstr, path_parts, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

const API: &str = "https://cms-myspass.vanilla-ott.com/api/";
const CDN: &str = "https://1754936693.rsc.cdn77.org";
const IMAGES: &str = "https://1403103913.rsc.cdn77.org";

fn video_id(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    if u.host_str()?.trim_start_matches("www.") != "myspass.de" {
        return None;
    }
    let p = path_parts(url);
    // `(?:[^/]+/)*(?P<id>\d+)/?[^/]*$`: the id is the last numeric segment, at most one segment from the end.
    let n = p.len();
    let digits = |s: &String| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
    if n >= 1 && digits(&p[n - 1]) {
        return Some(p[n - 1].clone());
    }
    if n >= 2 && digits(&p[n - 2]) && !url.ends_with('/') {
        return Some(p[n - 2].clone());
    }
    None
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// The anonymous API token and the HLS CDN base from the web app's bundle.
fn app_config(js: &str) -> Option<(String, Option<String>)> {
    let token = search(js, &[r#"\):\w+\.set\("Authorization","Bearer ([0-9a-f]{32,})"\)"#, r#"set\("Authorization","Bearer ([0-9a-f]{32,})"\)"#])?;
    let cdn = search(js, &[r"`(https://\d+\.rsc\.cdn77\.org)\$\{\w+\}`;return\{"]);
    Some((token, cdn))
}

fn media(v: &Value, id: &str, url: &str, cdn: &str) -> Result<Media> {
    let item = v["data"].as_array().and_then(|a| a.first()).ok_or_else(|| ExtractError::unavailable("MySpass: this video does not exist"))?;
    let a = &item["attributes"];
    let path = jstr(a, &["video_url"]).filter(|p| !p.is_empty()).ok_or_else(|| ExtractError::unavailable("MySpass: no stream for this video"))?;
    let stream = if path.starts_with("http") { path } else { format!("{cdn}{path}") };
    let ts = jstr(a, &["publish_date"]).and_then(|t| unix_from_iso(&t));
    Ok(Media {
        id: id.to_string(),
        title: jstr(a, &["title"]).unwrap_or_else(|| id.to_string()),
        extractor: "MySpass".into(),
        webpage_url: url.to_string(),
        description: jstr(a, &["teaser_text"]).filter(|d| !d.trim().is_empty()),
        duration: jnum(a, &["play_length"]).filter(|d| *d > 0.0),
        timestamp: ts,
        upload_date: ts.map(crate::extract::util::date_from_unix),
        channel: jstr(a, &["format", "data", "attributes", "name"]),
        thumbnail: jstr(a, &["original_image"]).map(|p| if p.starts_with("http") { p } else { format!("{IMAGES}{p}") }),
        tags: jstr(a, &["keywords"]).map(|k| k.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()).unwrap_or_default(),
        formats: vec![Format::hls("hls", &stream)],
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page_url, html) = http.get_text(url, &[]).await?;
    let app = search(&html, &[r#"src="(/_next/static/chunks/pages/_app-[^"]+\.js)""#]).ok_or_else(|| ExtractError::parse("MySpass: no web app bundle on the page"))?;
    let (_, js) = http.get_text(&format!("https://www.myspass.de{app}"), &[]).await?;
    let (token, cdn) = app_config(&js).ok_or_else(|| ExtractError::parse("MySpass: no API token in the web app bundle"))?;
    let auth = format!("Bearer {token}");
    let q = format!(
        "{API}videos?filters%5Bunique_id%5D%5B%24eqi%5D={id}&populate%5Bseason%5D%5Bfields%5D=name&populate%5Bformat%5D%5Bfields%5D=name"
    );
    let v = http.get_json(&q, &[("Authorization", &auth)]).await?;
    Ok(Extracted::Video(media(&v, &id, &page_url, cdn.as_deref().unwrap_or(CDN))?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(
            video_id("http://www.myspass.de/myspass/shows/tvshows/absolute-mehrheit/Absolute-Mehrheit-vom-17022013-Die-Highlights-Teil-2--/11741/").as_deref(),
            Some("11741")
        );
        assert_eq!(video_id("https://www.myspass.de/channels/tv-total-raabigramm/17033/20831/").as_deref(), Some("20831"));
        assert_eq!(video_id("https://www.myspass.de/folge/tv-total/Novak-Puffovic-bei-bester-Laune--/44996").as_deref(), Some("44996"));
        assert!(!matches("https://www.myspass.de/"));
        assert!(!matches("https://www.myspass.de/shows/tv-total"));
    }

    #[test]
    fn bundle() {
        let js = r#"if("getSubscriptionPlans"===t)return e.set("Authorization","Bearer 62ffaa"),e;r?e.set("Authorization",`Bearer ${r||""}`):e.set("Authorization","Bearer 0123456789abcdef0123456789abcdef01")}  d=`https://1754936693.rsc.cdn77.org${u}`;return{"@context":"#;
        let (t, cdn) = app_config(js).unwrap();
        assert_eq!(t, "0123456789abcdef0123456789abcdef01");
        assert_eq!(cdn.as_deref(), Some("https://1754936693.rsc.cdn77.org"));
    }

    #[test]
    fn parse() {
        let v: Value = serde_json::from_str(r#"{"data":[{"id":4007,"attributes":{"unique_id":"44996","title":"Novak Puffovic bei bester Laune","teaser_text":"Frohes","play_length":2941,"video_url":"/TVtotal2/44996/master.m3u8","original_image":"/i/44996.jpg","publish_date":"2022-01-12T20:20:00.000Z","keywords":"a, b","format":{"data":{"id":1,"attributes":{"name":"TV total"}}}}}]}"#).unwrap();
        let m = media(&v, "44996", "u", CDN).unwrap();
        assert_eq!(m.formats[0].url, "https://1754936693.rsc.cdn77.org/TVtotal2/44996/master.m3u8");
        assert_eq!(m.channel.as_deref(), Some("TV total"));
        assert_eq!(m.upload_date.as_deref(), Some("20220112"));
        let none: Value = serde_json::from_str(r#"{"data":[]}"#).unwrap();
        assert_eq!(media(&none, "1", "u", CDN).unwrap_err().code, "VIDEO_UNAVAILABLE");
    }
}
