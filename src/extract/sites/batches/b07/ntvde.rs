//! n-tv.de Mediathek videos (`n-tv.de/mediathek/videos|magazine/<section>/<slug>-article<n>.html`): the page's video
//! record (Next.js data, or the older `$("#playerwrapper").data("player", ...)` setup) with its progressive MP4, HLS and
//! DASH links.

use super::common::{js_json_after, next_data, page};
use crate::extract::util::{date_from_unix, find_objects_with, jnum, jstr, meta, path_parts, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

pub fn matches(url: &str) -> bool {
    article_id(url).is_some()
}

fn article_id(url: &str) -> Option<String> {
    if crate::extract::util::host(url) != "n-tv.de" {
        return None;
    }
    let p = path_parts(url);
    if p.len() != 4 || p[0] != "mediathek" || !matches!(p[1].as_str(), "videos" | "magazine") {
        return None;
    }
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"-article([^/?#]+)\.html$").unwrap());
    re.captures(&p[3]).map(|c| c[1].to_string())
}

struct Found {
    formats: Vec<Format>,
    title: Option<String>,
    duration: Option<f64>,
    timestamp: Option<i64>,
    thumbnail: Option<String>,
    description: Option<String>,
}

/// The Next.js video item for this article (its `video` object holds the stream links).
fn from_next(data: &Value, id: &str, page_url: &str) -> Option<Found> {
    let mut cands = Vec::new();
    find_objects_with(data, "video", &mut cands);
    let cands: Vec<&Value> = cands.into_iter().filter(|o| o["video"].get("web-hls").is_some() || o["video"].get("mp4").is_some()).collect();
    let bare = |u: &str| u.split(['?', '#']).next().unwrap_or(u).trim_start_matches("https:").trim_start_matches("http:").to_string();
    let item = cands
        .iter()
        .find(|o| jstr(o, &["url"]).is_some_and(|u| bare(&u) == bare(page_url)) || jstr(o, &["fields", "old-id"]).as_deref() == Some(id))
        .or(cands.first())?;
    let v = &item["video"];
    let mut formats = Vec::new();
    if let Some(u) = jstr(v, &["web-prog"]).or_else(|| jstr(v, &["mp4"])) {
        formats.push(Format::http("http", &u, "mp4"));
    }
    if let Some(u) = jstr(v, &["web-hls"]).or_else(|| jstr(v, &["ios"])) {
        formats.push(Format::hls("hls", &u));
    }
    if let Some(u) = jstr(v, &["web-dash"]).or_else(|| jstr(v, &["android-dash"])) {
        formats.push(Format::dash("dash", &u));
    }
    Some(Found {
        formats,
        title: jstr(item, &["title"]),
        duration: jnum(item, &["durationMillis"]).map(|d| d / 1000.0),
        timestamp: jstr(item, &["publishedAt"]).and_then(|t| unix_from_iso(&t)),
        thumbnail: jstr(item, &["image", "defaultUrl"]),
        description: jstr(item, &["leadtext"]),
    })
}

/// The older page: `$("#playerwrapper").data("player", {setup: {source: {progressive, hls, dash}, length}})`.
fn from_player_setup(html: &str) -> Option<Found> {
    static RE: OnceLock<Regex> = OnceLock::new();
    static IVW: OnceLock<Regex> = OnceLock::new();
    let marker = RE.get_or_init(|| Regex::new(r##"\$\(\s*"#playerwrapper"\s*\)\s*\.data\(\s*"player",\s*"##).unwrap());
    let start = marker.find(html)?.end();
    let rest = IVW.get_or_init(|| Regex::new(r"ivw:[^},]+").unwrap()).replace_all(&html[start..], "");
    let data = super::common::js_json_at(&rest, 0)?;
    let src = &data["setup"]["source"];
    let mut formats = Vec::new();
    if let Some(u) = jstr(src, &["progressive"]) {
        formats.push(Format::http("http", &u, "mp4"));
    }
    if let Some(u) = jstr(src, &["hls"]) {
        formats.push(Format::hls("hls", &u));
    }
    if let Some(u) = jstr(src, &["dash"]) {
        formats.push(Format::dash("dash", &u));
    }
    static ART: OnceLock<Regex> = OnceLock::new();
    let info = js_json_after(html, ART.get_or_init(|| Regex::new(r"article:").unwrap()));
    Some(Found {
        formats,
        title: info.as_ref().and_then(|i| jstr(i, &["headline"])),
        duration: jnum(&data["setup"]["source"], &["length"]),
        timestamp: info.as_ref().and_then(|i| jnum(i, &["publishedDateAsUnixTimeStamp"])).map(|t| t as i64),
        thumbnail: None,
        description: None,
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = article_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page_url, html) = page(http, url, "n-tv.de", &[]).await?;
    let found = next_data(&html)
        .and_then(|d| from_next(&d, &id, &page_url))
        .filter(|f| !f.formats.is_empty())
        .or_else(|| from_player_setup(&html))
        .filter(|f| !f.formats.is_empty())
        .ok_or_else(|| ExtractError::unavailable("n-tv.de: no video on this page"))?;
    let title = found.title.or_else(|| meta(&html, &["og:title"])).unwrap_or_else(|| id.clone());
    let timestamp = found.timestamp.or_else(|| meta(&html, &["article:published_time", "date"]).and_then(|t| unix_from_iso(&t)));
    Ok(Extracted::Video(Media {
        id,
        title,
        extractor: "n-tv.de".into(),
        webpage_url: page_url,
        description: found.description.or_else(|| meta(&html, &["og:description", "description"])),
        thumbnail: found.thumbnail.or_else(|| meta(&html, &["og:image"])),
        duration: found.duration,
        timestamp,
        upload_date: timestamp.map(date_from_unix),
        formats: found.formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(
            article_id("http://www.n-tv.de/mediathek/videos/panorama/Schnee-und-Glaette-fuehren-zu-zahlreichen-Unfaellen-und-Staus-article14438086.html").as_deref(),
            Some("14438086")
        );
        assert_eq!(
            article_id("https://www.n-tv.de/mediathek/magazine/auslandsreport/Juedische-Siedler-wollten-Rache-die-wollten-nur-toeten-article24523089.html").as_deref(),
            Some("24523089")
        );
        assert!(article_id("https://www.n-tv.de/politik/Irgendwas-article24523089.html").is_none());
        assert!(article_id("https://www.n-tv.de/mediathek/videos/").is_none());
    }

    #[test]
    fn next_item() {
        let d: Value = serde_json::from_str(r#"{"props":{"items":[
            {"type":"video","title":"Other","url":"https://www.n-tv.de/x-article1.html","video":{"web-hls":"https://s/other.m3u8"}},
            {"type":"video","title":"Juedische Siedler","url":"https://www.n-tv.de/mediathek/magazine/a/b-article24523089.html","durationMillis":326000,"publishedAt":"2023-11-11T08:38:14",
             "video":{"mp4":"https://s/a.mp4","web-prog":"https://s/prog.mp4","web-hls":"https://s/a.m3u8","web-dash":"https://s/a.mpd"},"fields":{"old-id":"24523089"}}]}}"#).unwrap();
        let f = from_next(&d, "24523089", "https://www.n-tv.de/mediathek/magazine/a/b-article24523089.html").unwrap();
        assert_eq!(f.title.as_deref(), Some("Juedische Siedler"));
        assert_eq!(f.formats.len(), 3);
        assert_eq!(f.formats[0].url, "https://s/prog.mp4");
        assert_eq!(f.duration, Some(326.0));
    }

    #[test]
    fn player_setup() {
        let html = r##"<script>var x = {article: {"headline":"Schnee","publishedDateAsUnixTimeStamp":1422892797}};
            $("#playerwrapper").data("player", {"setup":{"source":{"progressive":"https://a/b.mp4","hls":"https://a/b.m3u8","length":67}}, "ivw": {ivw: "abc"}});</script>"##;
        let f = from_player_setup(html).unwrap();
        assert_eq!(f.formats.len(), 2);
        assert_eq!(f.title.as_deref(), Some("Schnee"));
        assert_eq!(f.timestamp, Some(1422892797));
    }
}
