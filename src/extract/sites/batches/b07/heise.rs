//! heise online (`heise.de/<section>/.../<slug>-<n>.html`): the article's video. Current pages play it in a TargetVideo
//! (Brid.tv) player (`<a-video type="targetvideo" entry-id=...>`), read from Brid's public video feed; older ones embed
//! Kaltura (partner 2238431) or YouTube (handed to dx's extractors), or a JW player fed from `heise.de/videout/feed`.

use super::common::{attrs, page};
use crate::extract::sites::{generic, kaltura};
use crate::extract::util::{date_from_unix, html_unescape, jnum, jstr, meta, parse_duration, path_parts, unix_from_iso, url_ext};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

/// heise's TargetVideo player (`targetVideoPlayerId` in the site's configuration).
const BRID_PLAYER: &str = "42856";
const KALTURA_PARTNER: &str = "2238431";

fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).unwrap())
}

pub fn matches(url: &str) -> bool {
    article_id(url).is_some()
}

fn article_id(url: &str) -> Option<String> {
    if crate::extract::util::host(url) != "heise.de" {
        return None;
    }
    let p = path_parts(url);
    if p.len() < 2 {
        return None;
    }
    static RE: OnceLock<Regex> = OnceLock::new();
    re(&RE, r"^[^/]+-([0-9]+)\.html$").captures(p.last()?).map(|c| c[1].to_string())
}

fn page_title(html: &str) -> Option<String> {
    let t = meta(html, &["fulltitle", "title"]).map(|t| t.trim().to_string()).filter(|t| t != "c't" && !t.is_empty());
    t.or_else(|| {
        static JW: OnceLock<Regex> = OnceLock::new();
        re(&JW, r#"<div[^>]+class="videoplayerjw"[^>]+data-title="([^"]+)""#).captures(html).map(|c| html_unescape(&c[1]))
    })
    .or_else(|| {
        static H1: OnceLock<Regex> = OnceLock::new();
        re(&H1, r#"(?s)<h1[^>]+\bclass=["'][^"']*(?:article_page_title|a-article-header__title)[^>]*>(.+?)<"#)
            .captures(html)
            .map(|c| html_unescape(c[1].trim()))
            .filter(|t| !t.is_empty())
    })
}

/// The `entry-id` of the page's video element, and whether it is a TargetVideo (Brid) player.
fn entry(html: &str) -> Option<(String, bool)> {
    static TAG: OnceLock<Regex> = OnceLock::new();
    let tag = re(&TAG, r#"(?s)<[a-z-]+\b[^>]*\bentry-id\s*=\s*["'][^"']+["'][^>]*>"#).find(html)?;
    let a = attrs(tag.as_str());
    let id = a.get("entry-id")?.clone();
    let brid = a.get("type").is_some_and(|t| t.eq_ignore_ascii_case("targetvideo")) || tag.as_str().starts_with("<a-video");
    Some((id, brid))
}

/// A Brid.tv video feed (`services.brid.tv/services/get/video/<player>/<id>.json`) as a video.
fn brid_media(feed: &Value, page_url: &str, title: Option<String>) -> Result<Media> {
    let v = feed["Video"].as_array().and_then(|a| a.first()).ok_or_else(|| ExtractError::unavailable("heise: video not found"))?;
    let bid = jstr(v, &["id"]).unwrap_or_default();
    let mut formats = Vec::new();
    let order = ["ld", "sd", "hsd", "hd", "fhd", "4k"];
    if let Some(src) = v["source"].as_object() {
        for (k, u) in src {
            let Some(u) = u.as_str().filter(|u| u.starts_with("http")) else { continue };
            let mut f = if url_ext(u).as_deref() == Some("m3u8") { Format::hls(k, u) } else { Format::http(k, u, "mp4") };
            f.format_note = Some(k.clone());
            f.preference = order.iter().position(|o| o == k).map(|p| p as i32);
            f.height = match k.as_str() {
                "ld" => Some(360),
                "sd" => Some(480),
                "hsd" => Some(540),
                "hd" => Some(720),
                "fhd" => Some(1080),
                "4k" => Some(2160),
                _ => None,
            };
            formats.push(f);
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("heise: this video has no files"));
    }
    // Videos moved over from Kaltura keep their Kaltura entry id, which is what yt-dlp has always called them.
    let id = jstr(v, &["import_guid"]).filter(|g| g.contains('_') && g.len() <= 12).unwrap_or(bid);
    let ts = jstr(v, &["schema", "uploadDate"]).and_then(|d| unix_from_iso(&d));
    Ok(Media {
        id: id.clone(),
        title: title.or_else(|| jstr(v, &["name"])).unwrap_or(id),
        extractor: "heise".into(),
        webpage_url: page_url.to_string(),
        description: jstr(v, &["description"]).filter(|d| !d.is_empty()),
        thumbnail: jstr(v, &["snapshots", "hd"]).or_else(|| jstr(v, &["image"])),
        duration: jnum(v, &["duration"]).or_else(|| jstr(v, &["duration"]).and_then(|d| parse_duration(&d))),
        upload_date: jstr(v, &["publish"]).map(|d| d.replace('-', "")).filter(|d| d.len() == 8).or(ts.map(date_from_unix)),
        formats,
        ..Default::default()
    })
}

/// The old JW feed (`<jwplayer:source file=... label=...>` items).
fn videout_formats(xml: &str) -> Vec<Format> {
    let Ok(doc) = roxmltree::Document::parse(xml) else { return vec![] };
    static H: OnceLock<Regex> = OnceLock::new();
    doc.descendants()
        .filter(|n| n.tag_name().name() == "source" && n.tag_name().namespace() == Some("http://rss.jwpcdn.com/"))
        .filter_map(|n| {
            let file = n.attribute("file")?;
            let label = n.attribute("label").unwrap_or("");
            let ext = url_ext(file).unwrap_or_default();
            let mut f = Format::http(&format!("{ext}_{label}"), file, if ext.is_empty() { "mp4" } else { &ext });
            f.format_note = Some(label.to_string());
            f.height = re(&H, r"^(?:.*?_)?([0-9]+)p$").captures(label).and_then(|c| c[1].parse().ok());
            Some(f)
        })
        .collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = article_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page_url, html) = page(http, url, "heise", &[]).await?;
    let title = page_title(&html);
    let embeds = generic::find_embeds(&page_url, &html);
    if let Some(k) = embeds.iter().find(|e| kaltura::matches(e)) {
        return Ok(Extracted::Url { url: k.clone() });
    }
    if let Some((entry_id, brid)) = entry(&html) {
        if brid && entry_id.chars().all(|c| c.is_ascii_digit()) {
            let feed = http.get_json(&format!("https://services.brid.tv/services/get/video/{BRID_PLAYER}/{entry_id}.json"), &[]).await?;
            return Ok(Extracted::Video(brid_media(&feed, &page_url, title)?));
        }
        return Ok(Extracted::Url { url: kaltura::canonical(KALTURA_PARTNER, &entry_id) });
    }
    let mut yt: Vec<String> = embeds.iter().filter(|e| crate::extract::sites::youtube::matches(e)).cloned().collect();
    // YouTube players behind a consent button are only named in the article's JSON-LD.
    for item in crate::extract::util::json_ld(&html) {
        let mut typed = Vec::new();
        crate::extract::util::find_objects_with(&item, "@type", &mut typed);
        for v in typed.into_iter().filter(|v| jstr(v, &["@type"]).as_deref() == Some("VideoObject")) {
            let Some(u) = jstr(&v, &["contentUrl"]).or_else(|| jstr(&v, &["embedUrl"])) else { continue };
            if let Some(u) = generic::embed_target(&page_url, &u).filter(|u| crate::extract::sites::youtube::matches(u)) {
                if !yt.contains(&u) {
                    yt.push(u);
                }
            }
        }
    }
    match yt.as_slice() {
        [one] => return Ok(Extracted::Url { url: one.clone() }),
        [_, ..] => {
            return Ok(Extracted::Playlist(Playlist {
                id,
                title: title.unwrap_or_default(),
                extractor: "heise".into(),
                webpage_url: page_url,
                entries: yt.iter().map(|u| Entry { url: u.clone(), ..Default::default() }).collect(),
                ..Default::default()
            }));
        }
        [] => {}
    }
    // The old JW player and its feed.
    static FEED: OnceLock<Regex> = OnceLock::new();
    static CONT: OnceLock<Regex> = OnceLock::new();
    static SEQ: OnceLock<Regex> = OnceLock::new();
    static FEED_Q: OnceLock<Regex> = OnceLock::new();
    static SEQ_Q: OnceLock<Regex> = OnceLock::new();
    let query = re(&FEED, r"/videout/feed\.json\?([^']+)").captures(&html).map(|c| c[1].to_string()).filter(|q| re(&FEED_Q, r"container=\d").is_match(q) && re(&SEQ_Q, r"sequenz=\d").is_match(q));
    let query = query.or_else(|| {
        let c = re(&CONT, r#"<div class="videoplayerjw"[^>]+data-container="([0-9]+)""#).captures(&html)?;
        let s = re(&SEQ, r#"<div class="videoplayerjw"[^>]+data-sequenz="([0-9]+)""#).captures(&html)?;
        Some(format!("container={}&sequenz={}", &c[1], &s[1]))
    });
    let Some(query) = query else {
        return Err(ExtractError::unavailable("heise: no video in this article"));
    };
    let (_, xml) = http.get_text(&format!("https://www.heise.de/videout/feed?{query}"), &[]).await?;
    let formats = videout_formats(&xml);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("heise: this video has no files"));
    }
    let ts = meta(&html, &["date"]).and_then(|d| unix_from_iso(&d));
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: title.unwrap_or(id),
        extractor: "heise".into(),
        webpage_url: page_url,
        description: meta(&html, &["og:description", "description"]),
        thumbnail: meta(&html, &["og:image"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(
            article_id("http://www.heise.de/video/artikel/Podcast-c-t-uplink-3-3-Owncloud-Tastaturen-Peilsender-Smartphone-2404147.html").as_deref(),
            Some("2404147")
        );
        assert_eq!(
            article_id("http://www.heise.de/newsticker/meldung/c-t-uplink-Owncloud-Tastaturen-Peilsender-Smartphone-2404251.html?wt_mc=rss.ho.beitrag.atom").as_deref(),
            Some("2404251")
        );
        assert_eq!(article_id("http://www.heise.de/ct/ausgabe/2016-12-Spiele-3214137.html").as_deref(), Some("3214137"));
        assert!(article_id("https://www.heise.de/newsticker/").is_none());
        assert!(article_id("https://www.heise.de/x-1.html").is_none());
    }

    #[test]
    fn players() {
        let html = r#"<h1 class="a-article-header__title">nachgehakt: Restric'tor </h1><a-video width="16" type="targetvideo" entry-id="2000684" instant></a-video>"#;
        assert_eq!(entry(html), Some(("2000684".into(), true)));
        assert_eq!(page_title(html).as_deref(), Some("nachgehakt: Restric'tor"));
        assert_eq!(entry(r#"<div class="x" entry-id="1_kkrq94sm"></div>"#), Some(("1_kkrq94sm".into(), false)));
        let feed: Value = serde_json::from_str(
            r#"{"Video":[{"id":"2000684","name":"ct10","import_guid":"1_ntrmio2s","duration":"786","publish":"2017-12-05",
            "source":{"sd":"https://cdn.target-video.com/live/partners/28579/sd/2000684.mp4","hd":"https://cdn.target-video.com/live/partners/28579/hd/2000684.mp4"}}]}"#,
        )
        .unwrap();
        let m = brid_media(&feed, "https://www.heise.de/a-1.html", Some("T".into())).unwrap();
        assert_eq!(m.id, "1_ntrmio2s");
        assert_eq!(m.formats.len(), 2);
        assert_eq!(m.duration, Some(786.0));
        assert_eq!(m.upload_date.as_deref(), Some("20171205"));
        let xml = r#"<rss xmlns:jwplayer="http://rss.jwpcdn.com/"><channel><item><jwplayer:source file="https://a/b_720p.mp4" label="720p"/></item></channel></rss>"#;
        let f = videout_formats(xml);
        assert_eq!(f[0].height, Some(720));
        assert_eq!(f[0].format_id, "mp4_720p");
    }
}
