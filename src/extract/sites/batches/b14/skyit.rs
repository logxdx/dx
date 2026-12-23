//! Sky Italia's video platform: the player (`player.sky.it/player/external.html?id=<n>&domain=<site>`), Sky TG24 and
//! Sky Sport articles, `video.sky.it` (and MasterChef / X Factor) video pages and live channels, Sky Arte, Cielo, and
//! TV8 (videos, the live stream and programme pages). Every video goes through the player's API
//! (`video.sky.it/api/v1/getVideoData`, with the per-site token from the player's configuration, which yt-dlp lists;
//! the older `apid.sky.it` host is being shut down), which gives the HLS playlist. Italy-only videos answer
//! GEO_BLOCKED.

use crate::extract::util::{html_unescape, host, jstr, meta, parse_duration, path_parts, query_param, url_join};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Thumbnail};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

const API: &str = "https://video.sky.it/api/v1";

/// The player's token for each embedding site (from `static.sky.it/static/skyplayer/conf.json`, as yt-dlp lists it).
fn token(domain: &str) -> &'static str {
    match domain {
        "cielo" => "Hh9O7M8ks5yi6nSROL7bKYz933rdf3GhwZlTLMgvy4Q",
        "hotclub" => "kW020K2jq2lk2eKRJD2vWEg832ncx2EivZlTLQput2C",
        "mtv8" => "A5Nn9GGb326CI7vP5e27d7E4PIaQjota",
        "salesforce" => "C6D585FD1615272C98DE38235F38BD86",
        "sitocommerciale" => "VJwfFuSGnLKnd9Phe9y96WkXgYDCguPMJ2dLhGMb2RE",
        "skyarte" => "LWk29hfiU39NNdq87ePeRach3nzTSV20o0lTv2001Cd",
        "theupfront" => "PRSGmDMsg6QMGc04Obpoy7Vsbn7i2Whp",
        _ => "F96WlOd8yoFmLQgiqv6fNQRvHZcsWk5jDaYnDvhbiJk",
    }
}

#[derive(Debug, PartialEq)]
enum Kind {
    /// A video id and the site it plays for.
    Video(String, &'static str),
    /// A live stream id (player link with `live=true`).
    Live(String),
    /// A page whose player names the video: the site, and how the page spells the id.
    Page(&'static str, PageId),
    /// `video.sky.it/diretta/<channel>`.
    LivePage,
    /// `tv8.it/streaming`.
    Tv8Live,
    /// A TV8 programme page.
    Tv8Playlist(String),
}

#[derive(Debug, PartialEq, Clone, Copy)]
enum PageId {
    /// `data-videoid="<n>"` (Sky TG24, Sky Sport).
    DataVideoId,
    /// `"embedUrl": "...player.sky.it/player/external.html?...id=<n>"` (Sky Arte).
    EmbedUrl,
    /// `videoId = "<n>"` (Cielo).
    VideoIdVar,
}

/// The number that ends a `<slug>-<n>` path segment.
fn trailing_id(seg: &str) -> Option<String> {
    let id = seg.rsplit('-').next()?;
    (!id.is_empty() && id.chars().all(|c| c.is_ascii_digit())).then(|| id.to_string())
}

fn kind(url: &str) -> Option<Kind> {
    let h = host(url);
    let p = path_parts(url);
    let s: Vec<&str> = p.iter().map(String::as_str).collect();
    let date_slug = || {
        // `.../<yyyy>/<mm>/<dd>/<slug>`.
        let n = s.len();
        (n >= 4
            && s[n - 4].len() == 4
            && s[n - 3].len() == 2
            && s[n - 2].len() == 2
            && s[n - 4..n - 1].iter().all(|x| x.chars().all(|c| c.is_ascii_digit())))
        .then_some(())
    };
    match h.as_str() {
        "player.sky.it" => {
            if !matches!(s.as_slice(), ["player", "external.html" | "social.html"]) {
                return None;
            }
            let id = query_param(url, "id").filter(|i| !i.is_empty() && i.chars().all(|c| c.is_ascii_digit()))?;
            if query_param(url, "live").as_deref() == Some("true") {
                return Some(Kind::Live(id));
            }
            let domain = match query_param(url, "domain").as_deref() {
                Some("cielo") => "cielo",
                Some("hotclub") => "hotclub",
                Some("mtv8") => "mtv8",
                Some("salesforce") => "salesforce",
                Some("sitocommerciale") => "sitocommerciale",
                Some("skyarte") => "skyarte",
                Some("theupfront") => "theupfront",
                _ => "sky",
            };
            Some(Kind::Video(id, domain))
        }
        "video.sky.it" if s.first() == Some(&"diretta") && s.len() >= 2 => Some(Kind::LivePage),
        "video.sky.it" | "masterchef.sky.it" | "xfactor.sky.it" => {
            let i = s.iter().position(|x| *x == "video")?;
            Some(Kind::Video(trailing_id(s.get(i + 1)?)?, "sky"))
        }
        "sport.sky.it" | "tg24.sky.it" => date_slug().map(|_| Kind::Page("sky", PageId::DataVideoId)),
        "arte.sky.it" if s.first() == Some(&"video") && s.len() >= 2 => Some(Kind::Page("skyarte", PageId::EmbedUrl)),
        "cielotv.it" if s.first() == Some(&"video") && s.get(1).is_some_and(|x| x.ends_with(".html")) => Some(Kind::Page("cielo", PageId::VideoIdVar)),
        "tv8.it" => match s.as_slice() {
            ["video" | "showvideo", slug, ..] => Some(Kind::Video(trailing_id(slug)?, "mtv8")),
            ["streaming", ..] => Some(Kind::Tv8Live),
            [section, id, ..] if !section.starts_with("video") => Some(Kind::Tv8Playlist(id.to_string())),
            _ => None,
        },
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// A getVideoData / getLivestream answer as a video.
fn parse_video(v: &Value, id: &str, url: &str) -> Result<Media> {
    let is_live = jstr(v, &["type"]).as_deref() == Some("live");
    let hls = jstr(v, &[if is_live { "streaming_url" } else { "hls_url" }]).filter(|u| u.starts_with("http"));
    let geo = v[if is_live { "geoblock" } else { "geob" }].as_u64().is_some_and(|g| g != 0) || v[if is_live { "geoblock" } else { "geob" }].as_bool() == Some(true);
    let Some(hls) = hls else {
        if geo {
            return Err(ExtractError::new("GEO_BLOCKED", "Sky Italia: this video plays only in Italy (try --proxy)"));
        }
        return Err(ExtractError::unavailable("Sky Italia: no stream for this video"));
    };
    let thumb = ["video_still", "video_still_medium", "thumb"].iter().find_map(|k| jstr(v, &[k]).filter(|s| !s.is_empty()));
    // `22/11/2020 09:09:52`, read as UTC as yt-dlp does.
    let ts = jstr(v, &["create_date"]).and_then(|d| {
        let (date, time) = d.split_once(' ').unwrap_or((&d, "00:00:00"));
        let p: Vec<&str> = date.split('/').collect();
        (p.len() == 3).then(|| crate::extract::util::unix_from_iso(&format!("{}-{}-{}T{time}Z", p[2], p[1], p[0])))?
    });
    let duration = v["duration_sec"].as_f64().filter(|d| *d > 0.0).or_else(|| jstr(v, &["duration"]).and_then(|d| parse_duration(&d)));
    Ok(Media {
        id: id.to_string(),
        title: jstr(v, &["title"]).map(|t| html_unescape(&t)).unwrap_or_else(|| id.to_string()),
        extractor: "skyit".into(),
        webpage_url: jstr(v, &["page_url"]).filter(|u| u.starts_with("http")).unwrap_or_else(|| url.to_string()),
        description: jstr(v, &["short_desc"]).filter(|d| !d.is_empty()),
        duration: if is_live { None } else { duration },
        timestamp: if is_live { None } else { ts },
        upload_date: if is_live { None } else { ts.map(crate::extract::util::date_from_unix) },
        is_live: Some(is_live),
        thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), width: None, height: None }).collect(),
        thumbnail: thumb,
        formats: vec![Format::hls("hls", &hls)],
        ..Default::default()
    })
}

async fn video(http: &Http, url: &str, id: &str, domain: &str) -> Result<Media> {
    let v = http.get_json(&format!("{API}/getVideoData?caller=sky&id={id}&token={}", token(domain)), &[]).await?;
    if v.get("asset_id").is_none() && v.get("hls_url").is_none() {
        // `{"error":2,"message":"2 - Vod id: 964361 NOT found"}`.
        let why = jstr(&v, &["message"]).unwrap_or_else(|| "no such video".into());
        return Err(ExtractError::unavailable(format!("Sky Italia: {why}")));
    }
    parse_video(&v, id, url)
}

async fn live(http: &Http, url: &str, id: &str, display_id: &str) -> Result<Media> {
    let v = http.get_json(&format!("{API}/getLivestream?id={id}"), &[]).await?;
    let mut m = parse_video(&v, display_id, url)?;
    m.webpage_url = url.to_string();
    Ok(m)
}

/// The video id a page's player names.
fn page_video_id(html: &str, how: PageId) -> Option<String> {
    static RES: OnceLock<[Regex; 3]> = OnceLock::new();
    let res = RES.get_or_init(|| {
        [
            Regex::new(r#"data-videoid="(\d+)""#).unwrap(),
            Regex::new(r#""embedUrl"\s*:\s*"(?:https:)?//player\.sky\.it/player/external\.html\?[^"]*\bid=(\d+)"#).unwrap(),
            Regex::new(r#"videoId\s*=\s*"(\d+)""#).unwrap(),
        ]
    });
    let re = &res[match how {
        PageId::DataVideoId => 0,
        PageId::EmbedUrl => 1,
        PageId::VideoIdVar => 2,
    }];
    re.captures(html).map(|c| c[1].to_string())
}

/// A live page's stream id: Next.js data, or the live player link.
fn live_asset_id(html: &str) -> Option<String> {
    if let Some(d) = next_data(html) {
        let a = &d["props"]["initialState"]["livePage"]["content"]["asset_id"];
        if let Some(id) = a.as_u64().map(|n| n.to_string()).or_else(|| a.as_str().map(str::to_string)) {
            return Some(id);
        }
    }
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"player\.sky\.it/player/external\.html\?id=(\d+)&(?:amp;)?live=true").unwrap());
    re.captures(html).map(|c| c[1].to_string())
}

fn next_data(html: &str) -> Option<Value> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"(?s)<script[^>]+id="__NEXT_DATA__"[^>]*>(.*?)</script>"#).unwrap());
    serde_json::from_str(&re.captures(html)?[1]).ok()
}

/// A TV8 programme page's latest videos: (link, id, title).
fn tv8_cards(data: &Value) -> Vec<(String, Option<String>, Option<String>)> {
    data["lastContent"]["cards"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| {
            let href = jstr(c, &["href"])?;
            Some((url_join("https://tv8.it", &href), jstr(c, &["extraData", "asset_id"]), jstr(c, &["title", "typography", "text"])))
        })
        .collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let m = match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Video(id, domain) => video(http, url, &id, domain).await?,
        Kind::Live(id) => live(http, url, &id, &id).await?,
        Kind::Page(domain, how) => {
            let (_, html) = http.get_text(url, &[]).await?;
            let id = page_video_id(&html, how).ok_or_else(|| ExtractError::unavailable("Sky Italia: no video on this page"))?;
            video(http, url, &id, domain).await?
        }
        Kind::LivePage => {
            let (page_url, html) = http.get_text(url, &[]).await?;
            let id = live_asset_id(&html).ok_or_else(|| ExtractError::unavailable("Sky Italia: no live stream on this page"))?;
            live(http, &page_url, &id, &id).await?
        }
        Kind::Tv8Live => {
            let mut m = live(http, url, "7", "tv8").await?;
            if let Ok(info) = http.get_json("https://tv8.it/api/getStreaming", &[]).await {
                if let Some(t) = jstr(&info, &["info", "title", "text"]) {
                    m.title = t;
                }
                if let Some(d) = jstr(&info, &["info", "description", "html"]) {
                    m.description = Some(html_unescape(&Regex::new(r"<[^>]+>").unwrap().replace_all(&d, "")).trim().to_string());
                }
            }
            m
        }
        Kind::Tv8Playlist(id) => {
            let (page_url, html) = http.get_text(url, &[]).await?;
            let data = next_data(&html).map(|d| d["props"]["pageProps"]["data"].clone()).ok_or_else(|| ExtractError::unavailable("TV8: no programme data on this page"))?;
            let entries = tv8_cards(&data).into_iter().map(|(u, i, t)| Entry { url: u, id: i, title: t, duration: None, uploader: None }).collect();
            return Ok(Extracted::Playlist(Playlist {
                id: id.clone(),
                title: jstr(&data, &["card", "desktop", "title", "text"]).or_else(|| meta(&html, &["og:title"])).unwrap_or(id),
                extractor: "tv8.it:playlist".into(),
                webpage_url: page_url,
                uploader: None,
                entries,
            }));
        }
    };
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links() {
        assert_eq!(kind("https://player.sky.it/player/external.html?id=631227&domain=sky"), Some(Kind::Video("631227".into(), "sky")));
        assert_eq!(kind("https://player.sky.it/player/external.html?id=1&live=true"), Some(Kind::Live("1".into())));
        assert_eq!(kind("https://video.sky.it/news/mondo/video/uomo-ucciso-da-uno-squalo-in-australia-631227"), Some(Kind::Video("631227".into(), "sky")));
        assert_eq!(kind("https://xfactor.sky.it/video/x-factor-2020-replay-audizioni-1-615820"), Some(Kind::Video("615820".into(), "sky")));
        assert_eq!(kind("https://masterchef.sky.it/video/masterchef-9-cosa-e-successo-nella-prima-puntata-562831"), Some(Kind::Video("562831".into(), "sky")));
        assert_eq!(kind("https://video.sky.it/diretta/tg24"), Some(Kind::LivePage));
        assert_eq!(kind("https://tg24.sky.it/mondo/2020/11/22/australia-squalo-uccide-uomo"), Some(Kind::Page("sky", PageId::DataVideoId)));
        assert_eq!(kind("https://sport.sky.it/calcio/serie-a/2022/11/03/brozovic-inter-news"), Some(Kind::Page("sky", PageId::DataVideoId)));
        assert_eq!(kind("https://tg24.sky.it/mondo"), None);
        assert_eq!(kind("https://arte.sky.it/video/oliviero-toscani-torino-galleria-mazzoleni-788962"), Some(Kind::Page("skyarte", PageId::EmbedUrl)));
        assert_eq!(kind("https://www.cielotv.it/video/Il-lunedi-e-sempre-un-dramma.html"), Some(Kind::Page("cielo", PageId::VideoIdVar)));
        assert_eq!(kind("https://www.tv8.it/video/ogni-mattina-ucciso-asino-di-andrea-lo-cicero-630529"), Some(Kind::Video("630529".into(), "mtv8")));
        assert_eq!(kind("https://www.tv8.it/video/964361"), Some(Kind::Video("964361".into(), "mtv8")));
        assert_eq!(kind("https://tv8.it/streaming"), Some(Kind::Tv8Live));
        assert_eq!(kind("https://tv8.it/sport/uefa-europa-league"), Some(Kind::Tv8Playlist("uefa-europa-league".into())));
    }

    #[test]
    fn answers_and_pages() {
        let v = json!({"asset_id":631227,"title":"Uomo ucciso da uno squalo in Australia","short_desc":"","geob":0,"create_date":"22/11/2020 09:09:52",
            "duration":"00:26","duration_sec":26,"video_still":"https://x/still.jpg","type":"vod","hls_url":"https://x/master.m3u8"});
        let m = parse_video(&v, "631227", "https://x").unwrap();
        assert_eq!((m.title.as_str(), m.duration, m.upload_date.as_deref(), m.timestamp), ("Uomo ucciso da uno squalo in Australia", Some(26.0), Some("20201122"), Some(1606036192)));
        assert_eq!(parse_video(&json!({"type":"vod","geob":1}), "1", "u").unwrap_err().code, "GEO_BLOCKED");
        let live = json!({"type":"live","geoblock":1,"streaming_url":"https://x/live.m3u8","title":"MTV8"});
        assert_eq!(parse_video(&live, "tv8", "u").unwrap().is_live, Some(true));
        assert_eq!(page_video_id(r#"<div data-videoid="631227">"#, PageId::DataVideoId).as_deref(), Some("631227"));
        assert_eq!(page_video_id(r#""embedUrl":"https://player.sky.it/player/external.html?id=788962""#, PageId::EmbedUrl).as_deref(), Some("788962"));
        assert_eq!(page_video_id(r#"var videoId = "123";"#, PageId::VideoIdVar).as_deref(), Some("123"));
        assert_eq!(live_asset_id(r#"src="https://player.sky.it/player/external.html?id=1&live=true""#).as_deref(), Some("1"));
        let d = json!({"lastContent":{"cards":[{"href":"/video/x-1145112?tag=a","extraData":{"asset_id":"1145112"},"title":{"typography":{"text":"T"}}},{"title":{}}]}});
        assert_eq!(tv8_cards(&d), vec![("https://tv8.it/video/x-1145112?tag=a".to_string(), Some("1145112".to_string()), Some("T".to_string()))]);
    }
}
