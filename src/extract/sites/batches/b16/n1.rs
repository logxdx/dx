//! N1 (`n1info.rs`, `n1info.si`, `n1info.ba`, `hr.n1info.com`, `sportklub.n1info.rs`, `nova.rs`): an article's videos —
//! the Brid / TargetVideo players (`$bp("Brid_..", {"video": id})`, HLS on `cdn-uc.brid.tv`), the old player's
//! `<video data-url=...>` asset links (`best-vod.umn.cdn.united.cloud/stream?asset=...`, HLS), and YouTube, Reddit and
//! Facebook iframes. One video answers as that video; several as a playlist (`<article>#dx-item=<video id>`).

use crate::extract::util::{html_title, html_unescape, meta, query_param, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

const ITEM: &str = "#dx-item=";

fn asset_id(url: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^https?://best-vod\.umn\.cdn\.united\.cloud/stream\?asset=([^&#]+)").unwrap());
    re.captures(url).map(|c| c[1].to_string())
}

fn article_id(url: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^https?://(?:(?:\w+\.)?n1info\.\w+|nova\.rs)/(?:[^/?#]+/){1,2}([^/?#]+)").unwrap());
    re.captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    asset_id(url).is_some() || article_id(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(id) = asset_id(url) {
        return Ok(Extracted::Video(Media {
            title: id.clone(),
            id,
            extractor: "N1InfoAsset".into(),
            webpage_url: url.to_string(),
            formats: vec![Format::hls("hls", url)],
            ..Default::default()
        }));
    }
    article(http, url).await
}

/// One video the article holds.
#[derive(Debug, PartialEq)]
enum Item {
    /// A Brid / TargetVideo video id.
    Brid(String),
    /// An old-player asset link, its id and thumbnail.
    Asset(String, Option<String>, Option<String>),
    /// An embed another extractor opens.
    Embed(String),
}

fn attrs(tag: &str) -> Vec<(String, String)> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"([a-zA-Z_:][-a-zA-Z0-9_:.]*)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>"']+))"#).unwrap());
    re.captures_iter(tag)
        .map(|c| (c[1].to_ascii_lowercase(), html_unescape(c.get(2).or(c.get(3)).or(c.get(4)).map(|m| m.as_str()).unwrap_or(""))))
        .collect()
}

fn get<'a>(a: &'a [(String, String)], k: &str) -> Option<&'a str> {
    a.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str()).filter(|v| !v.is_empty())
}

fn items(html: &str) -> Vec<Item> {
    static BP: OnceLock<Regex> = OnceLock::new();
    static VIDEO: OnceLock<Regex> = OnceLock::new();
    static IFRAME: OnceLock<Regex> = OnceLock::new();
    let bp = BP.get_or_init(|| Regex::new(r#"\$bp\("(?:Brid|TargetVideo)_\d+",\s(.+)\);"#).unwrap());
    let mut out = Vec::new();
    let bids: Vec<Item> = bp
        .captures_iter(html)
        .filter_map(|c| serde_json::from_str::<Value>(&c[1]).ok())
        .filter_map(|v| match &v["video"] {
            Value::String(s) if !s.is_empty() => Some(s.clone()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        })
        .map(Item::Brid)
        .collect();
    if !bids.is_empty() {
        out.extend(bids);
    } else {
        // The old player, still in older articles.
        let video = VIDEO.get_or_init(|| Regex::new(r"<video[^>]+>").unwrap());
        for m in video.find_iter(html) {
            let a = attrs(m.as_str());
            if let Some(u) = get(&a, "data-url") {
                let thumb = get(&a, "data-thumbnail").or(get(&a, "data-default_thumbnail")).filter(|t| t.starts_with("http")).map(str::to_string);
                out.push(Item::Asset(u.to_string(), get(&a, "id").map(str::to_string), thumb));
            }
        }
    }
    let iframe = IFRAME.get_or_init(|| Regex::new(r"<iframe[^>]+>").unwrap());
    for m in iframe.find_iter(html) {
        let a = attrs(m.as_str());
        let Some(src) = get(&a, "src") else { continue };
        let host = url::Url::parse(src).ok().and_then(|u| u.host_str().map(str::to_string)).unwrap_or_default();
        let take = match host.as_str() {
            "www.youtube.com" | "www.redditmedia.com" => true,
            "www.facebook.com" => src.contains("plugins/video"),
            _ => false,
        };
        if take {
            out.push(Item::Embed(src.to_string()));
        }
    }
    out
}

fn site_id(html: &str) -> Option<String> {
    static SITE: OnceLock<Regex> = OnceLock::new();
    static PARTNER: OnceLock<Regex> = OnceLock::new();
    if let Some(c) = SITE.get_or_init(|| Regex::new(r"site:(\d+)").unwrap()).captures(html) {
        return Some(c[1].to_string());
    }
    let content = meta(html, &["contenturl"])?;
    PARTNER.get_or_init(|| Regex::new(r"partners/(\d+)").unwrap()).captures(&content).map(|c| c[1].to_string())
}

async fn article(http: &Http, url: &str) -> Result<Extracted> {
    let (page, want) = match url.split_once(ITEM) {
        Some((p, w)) => (p.to_string(), Some(w.to_string())),
        None => (url.to_string(), None),
    };
    let display = article_id(&page).unwrap_or_default();
    let (_, html) = http.get_text(&page, &[]).await?;
    let title = meta(&html, &["og:title"]).or_else(|| html_title(&html)).unwrap_or_else(|| display.clone());
    let ts = meta(&html, &["article:published_time", "og:published_time"]).and_then(|t| unix_from_iso(&t));
    let thumb = meta(&html, &["thumbnailurl"]);
    let found = items(&html);
    let site = site_id(&html);
    let brid_media = |vid: &str| -> Result<Media> {
        let site = site.clone().ok_or_else(|| ExtractError::parse("N1: the article names no Brid site id"))?;
        Ok(Media {
            id: vid.to_string(),
            title: title.clone(),
            extractor: "N1Info:article".into(),
            webpage_url: format!("{page}{ITEM}{vid}"),
            timestamp: ts,
            upload_date: ts.map(crate::extract::util::date_from_unix),
            thumbnail: thumb.clone(),
            formats: vec![Format::hls("hls", &format!("https://cdn-uc.brid.tv/live/partners/{site}/streaming/{vid}/{vid}.m3u8"))],
            ..Default::default()
        })
    };
    if let Some(w) = want {
        if found.iter().any(|i| *i == Item::Brid(w.clone())) {
            return brid_media(&w).map(Extracted::Video);
        }
        return Err(ExtractError::unavailable("N1: that video is not in this article"));
    }
    let entry_for = |i: &Item| -> Entry {
        match i {
            Item::Brid(v) => Entry { url: format!("{page}{ITEM}{v}"), id: Some(v.clone()), title: Some(title.clone()), ..Default::default() },
            Item::Asset(u, id, _) => Entry { url: u.clone(), id: id.clone().or_else(|| query_param(u, "asset")), title: Some(title.clone()), ..Default::default() },
            Item::Embed(u) => Entry { url: u.clone(), ..Default::default() },
        }
    };
    match found.as_slice() {
        [] => Err(ExtractError::unavailable("N1: no video in this article")),
        [Item::Brid(v)] => {
            let mut m = brid_media(v)?;
            m.webpage_url = page.clone();
            Ok(Extracted::Video(m))
        }
        [Item::Asset(u, id, th)] if asset_id(u).is_some() => Ok(Extracted::Video(Media {
            id: id.clone().or_else(|| asset_id(u)).unwrap_or_default(),
            title: title.clone(),
            extractor: "N1Info:article".into(),
            webpage_url: page.clone(),
            timestamp: ts,
            upload_date: ts.map(crate::extract::util::date_from_unix),
            thumbnail: th.clone(),
            formats: vec![Format::hls("hls", u)],
            ..Default::default()
        })),
        [Item::Embed(u)] => Ok(Extracted::Url { url: u.clone() }),
        many => Ok(Extracted::Playlist(Playlist {
            id: display,
            title: title.clone(),
            extractor: "N1Info:article".into(),
            webpage_url: page.clone(),
            uploader: None,
            entries: many.iter().map(entry_for).collect(),
        })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(
            asset_id("https://best-vod.umn.cdn.united.cloud/stream?asset=ljsottomazilirija3060921-n1info-si-worldwide&stream=hp1400&t=0&player=m3u8v").as_deref(),
            Some("ljsottomazilirija3060921-n1info-si-worldwide")
        );
        assert!(matches("https://sportklub.n1info.rs/tenis/us-open/glava-telo-igra-kako-je-novak-ispustio-istorijsku-sansu/"));
        assert!(matches("https://n1info.si/novice/svet/v-srbiji-samo-ta-konec-tedna-vec-kot-200-pozarov/"));
        assert!(matches("https://nova.rs/vesti/politika/zaklina-tatalovic-ani-brnabic-pricate-lazi-video/"));
        assert!(matches("https://hr.n1info.com/vijesti/pravobraniteljica-o-ubojstvu-u-zagrebu-radi-se-o-doista-nezapamcenoj-situaciji/"));
        assert_eq!(article_id("https://n1info.rs/vesti/cuta-biti-u-kosovskoj-mitrovici/").as_deref(), Some("cuta-biti-u-kosovskoj-mitrovici"));
        assert!(!matches("https://n1info.rs/"));
        assert!(!matches("https://tv.nova.cz/clanek/a/b.html"));
    }

    #[test]
    fn page_items() {
        let html = r#"<script>$bp("TargetVideo_40939923", {"video":"2025974","width":"16","height":"9","id":"39568"});</script>
            <meta itemprop="contentUrl" content="https://cdn-uc.brid.tv/live/partners/26827/sd/2025974.mp4" />
            <iframe width="560" src="https://www.youtube.com/embed/abc"></iframe><iframe src="https://ads.example.com/x"></iframe>"#;
        assert_eq!(items(html), vec![Item::Brid("2025974".into()), Item::Embed("https://www.youtube.com/embed/abc".into())]);
        assert_eq!(site_id(html).as_deref(), Some("26827"));
        let old = r#"<video id="v1" data-url="https://best-vod.umn.cdn.united.cloud/stream?asset=x&amp;stream=hp1400" data-thumbnail="https://n1info.si/t.jpg">"#;
        assert_eq!(
            items(old),
            vec![Item::Asset("https://best-vod.umn.cdn.united.cloud/stream?asset=x&stream=hp1400".into(), Some("v1".into()), Some("https://n1info.si/t.jpg".into()))]
        );
    }
}
