//! The New York Times: video links (`nytimes.com/video/<section>/<id>/<slug>.html`, the old
//! `graphics8.nytimes.com/bcvideo/...?videoId=` player) through the GraphQL API NYT's own video player calls, which
//! needs no page; articles (`nytimes.com/YYYY/MM/DD/...`), whose page lists the videos and audio they carry. Article
//! pages are behind a bot check (DataDome) that dx doesn't solve, so those usually answer `BLOCKED`. NYT Cooking
//! guides (their videos, by id) and recipes (the HLS link in the page data) sit behind the same check.

use crate::extract::util::{date_from_unix, find_objects_with, host, html_title, jnum, json_at, jstr, path_parts, query_param, unix_from_iso, url_ext};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Thumbnail};
use serde_json::{json, Value};
use sha1::{Digest, Sha1};

const GRAPHQL: &str = "https://samizdat-graphql.nytimes.com/graphql/v2";
/// The public key NYT's video player sends as its app token.
const TOKEN: &str = "MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAuNIzKBOFB77aT/jN/FQ+/QVKWq5V1ka1AYmCR9hstz1pGNPH5ajOU9gAqta0T89iPnhjwla+3oec/Z3kGjxbpv6miQXufHFq3u2RC6HyU458cLat5kVPSOQCe3VVB5NRpOlRuwKHqn0txfxnwSSj8mqzstR997d3gKB//RO9zE16y3PoWlDQXkASngNJEWvL19iob/xwAkfEWCjyRILWFY0JYX3AvLMSbq7wsqOCE5srJpo7rRU32zsByhsp1D5W9OYqqwDmflsgCEQy2vqTsJjrJohuNg+urMXNNZ7Y3naMoqttsGDrWVxtPBafKMI8pM2ReNZBbGQsQXRzQNo7+QIDAQAB";
const QUERY: &str = "query VideoQuery($id: String!) { video(id: $id) { ... on Video { bylines { renderedRepresentation } duration firstPublished promotionalHeadline promotionalMedia { ... on Image { crops { name renditions { name width height url } } } } renditions { type width height url bitrate } summary } } }";
/// The namespace NYT derives its `nyt://video/<uuid>` ids in (UUID v5).
const NAMESPACE: [u8; 16] = [0x36, 0xdd, 0x61, 0x9a, 0x56, 0xdc, 0x59, 0x5b, 0x9e, 0x09, 0x37, 0xf4, 0x15, 0x2c, 0x7b, 0x5d];

fn uuid5(ns: &[u8; 16], name: &str) -> [u8; 16] {
    let mut h = Sha1::new();
    h.update(ns);
    h.update(name.as_bytes());
    let d = h.finalize();
    let mut u = [0u8; 16];
    u.copy_from_slice(&d[..16]);
    u[6] = (u[6] & 0x0f) | 0x50;
    u[8] = (u[8] & 0x3f) | 0x80;
    u
}

fn uuid_str(u: &[u8; 16]) -> String {
    let h: String = u.iter().map(|b| format!("{b:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
}

/// `nyt://video/<uuid>` for a numeric video id (what NYT's `id-to-uri.js` does).
fn video_uri(id: &str) -> String {
    let video_ns = uuid5(&NAMESPACE, "video");
    format!("nyt://video/{}", uuid_str(&uuid5(&video_ns, id)))
}

fn video_id(url: &str) -> Option<String> {
    let h = host(url);
    let p = path_parts(url);
    let num = |s: &str| (s.len() >= 9 && s.chars().all(|c| c.is_ascii_digit())).then(|| s.to_string());
    if h == "graphics8.nytimes.com" && p.first().map(String::as_str) == Some("bcvideo") {
        return query_param(url, "videoId").and_then(|v| num(&v));
    }
    if h == "nytimes.com" && p.first().map(String::as_str) == Some("video") {
        return p.iter().skip(1).find_map(|s| num(s));
    }
    None
}

fn is_article(url: &str) -> bool {
    let p = path_parts(url);
    host(url) == "nytimes.com"
        && p.len() >= 4
        && p[0].len() == 4
        && p[..3].iter().all(|s| s.chars().all(|c| c.is_ascii_digit()))
        && !matches!(p[3].as_str(), "books" | "podcasts")
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some() || is_article(url) || cooking(url).is_some()
}

/// NYT Cooking: a guide (`cooking.nytimes.com/guides/<slug>`) or a recipe (`/recipes/<number>[-slug]`), with its id.
fn cooking(url: &str) -> Option<(bool, String)> {
    let p = path_parts(url);
    if host(url) != "cooking.nytimes.com" || p.len() < 2 {
        return None;
    }
    match p[0].as_str() {
        "guides" if p[1].chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') => Some((true, p[1].clone())),
        "recipes" => {
            let num: String = p[1].chars().take_while(char::is_ascii_digit).collect();
            (!num.is_empty()).then_some((false, num))
        }
        _ => None,
    }
}

/// A Cooking guide's videos: the lead player's id, then the ids of its `video-item` blocks.
fn guide_videos(html: &str) -> (Option<String>, Vec<String>) {
    use regex::Regex;
    use std::sync::OnceLock;
    static LEAD: OnceLock<Regex> = OnceLock::new();
    static ITEM: OnceLock<Regex> = OnceLock::new();
    let lead = LEAD.get_or_init(|| Regex::new(r#"data-video-player-id="(\d+)"></div>"#).unwrap());
    let item = ITEM.get_or_init(|| Regex::new(r#"<[a-z]+[^>]*class="[^"]*\bvideo-item\b[^"]*"[^>]*>"#).unwrap());
    let id_attr = |tag: &str| {
        let at = tag.find("data-video-id=\"")? + 15;
        let id: String = tag[at..].chars().take_while(char::is_ascii_digit).collect();
        (!id.is_empty()).then_some(id)
    };
    let mut items: Vec<String> = Vec::new();
    for t in item.find_iter(html) {
        if let Some(id) = id_attr(t.as_str()) {
            if !items.contains(&id) {
                items.push(id);
            }
        }
    }
    (lead.captures(html).map(|c| c[1].to_string()), items)
}

async fn cooking_extract(http: &Http, url: &str, guide: bool, page_id: &str) -> Result<Extracted> {
    use crate::extract::util::{json_after_re, meta};
    let (page_url, html) = http.get_text(url, &[]).await?;
    if guide {
        let title = meta(&html, &["og:title", "twitter:title"]).unwrap_or_else(|| page_id.to_string());
        let (lead, mut items) = guide_videos(&html);
        if items.is_empty() {
            let lead = lead.ok_or_else(|| ExtractError::unavailable("NYT Cooking: no video in this guide"))?;
            let Extracted::Video(mut m) = video(http, &lead).await? else { unreachable!() };
            m.title = title;
            m.extractor = "NYTimesCookingGuide".into();
            m.webpage_url = page_url;
            return Ok(Extracted::Video(m));
        }
        if let Some(l) = lead.filter(|l| !items.contains(l)) {
            items.push(l);
        }
        return Ok(Extracted::Playlist(Playlist {
            id: page_id.to_string(),
            title,
            extractor: "NYTimesCookingGuide".into(),
            webpage_url: page_url,
            uploader: None,
            entries: items
                .into_iter()
                .map(|id| Entry { url: format!("https://www.nytimes.com/video/{id}"), id: Some(id), ..Default::default() })
                .collect(),
        }));
    }
    let re = regex::Regex::new(r#"<script[^>]+id="__NEXT_DATA__"[^>]*>"#).unwrap();
    let next = json_after_re(&html, &re).ok_or_else(|| ExtractError::parse("NYT Cooking: no page data"))?;
    let recipe = next.pointer("/props/pageProps/recipe").ok_or_else(|| ExtractError::parse("NYT Cooking: no recipe in the page data"))?;
    Ok(Extracted::Video(recipe_media(recipe, page_id, &page_url)?))
}

fn recipe_media(recipe: &Value, page_id: &str, page_url: &str) -> Result<Media> {
    let src = jstr(recipe, &["videoSrc"]).filter(|u| u.starts_with("http")).ok_or_else(|| ExtractError::unavailable("NYT Cooking: this recipe has no video"))?;
    let ts = jnum(recipe, &["publishedAt"]).map(|t| t as i64);
    let thumbnails: Vec<Thumbnail> = recipe
        .pointer("/image/crops/recipe")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|u| u.as_str().filter(|u| u.starts_with("http")))
        .map(|u| Thumbnail { url: u.to_string(), width: None, height: None })
        .collect();
    let id = jnum(recipe, &["id"]).map(|n| (n as u64).to_string()).or_else(|| jstr(recipe, &["id"])).unwrap_or_else(|| page_id.to_string());
    Ok(Media {
        title: jstr(recipe, &["title"]).unwrap_or_else(|| id.clone()),
        id,
        extractor: "NYTimesCookingRecipe".into(),
        webpage_url: page_url.to_string(),
        description: jstr(recipe, &["topnote"]),
        uploader: jstr(recipe, &["contentAttribution", "cardByline"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnail: thumbnails.last().map(|t| t.url.clone()),
        thumbnails,
        formats: vec![Format::hls("hls", &src)],
        ..Default::default()
    })
}

fn formats_from(v: &Value) -> Vec<Format> {
    let mut out: Vec<Format> = Vec::new();
    for r in v["renditions"].as_array().into_iter().flatten() {
        let Some(u) = jstr(r, &["url"]).filter(|u| u.starts_with("http")) else { continue };
        let kind = jstr(r, &["type"]).unwrap_or_default();
        if kind == "thumbs" || out.iter().any(|f| f.url == u) {
            continue;
        }
        match url_ext(&u).as_deref() {
            Some("m3u8") => out.push(Format::hls(if kind.is_empty() { "hls" } else { &kind }, &u)),
            Some("mpd") => {} // NYT's DASH manifests answer 404.
            ext => {
                let mut f = Format::http(&kind, &u, ext.unwrap_or("mp4"));
                f.width = jnum(r, &["width"]).map(|x| x as u32).filter(|x| *x > 0);
                f.height = jnum(r, &["height"]).map(|x| x as u32).filter(|x| *x > 0);
                f.tbr = jnum(r, &["bitrate"]).map(|b| b / 1000.0).filter(|b| *b > 0.0);
                // The 1080p `.mov` is the syndication master: large, and an odd container.
                if f.ext == "mov" {
                    f.preference = Some(-1);
                }
                out.push(f);
            }
        }
    }
    out
}

fn thumbnails_from(v: &Value) -> Vec<Thumbnail> {
    let mut rends = Vec::new();
    find_objects_with(&v["promotionalMedia"], "url", &mut rends);
    rends
        .into_iter()
        .filter_map(|r| {
            Some(Thumbnail { url: jstr(r, &["url"])?, width: jnum(r, &["width"]).map(|x| x as u32), height: jnum(r, &["height"]).map(|x| x as u32) })
        })
        .collect()
}

fn media_from(v: &Value, id: &str) -> Result<Media> {
    let formats = formats_from(v);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("New York Times: no such video, or it has no playable file"));
    }
    let ts = jstr(v, &["firstPublished"]).and_then(|t| unix_from_iso(&t));
    let thumbnails = thumbnails_from(v);
    let byline: Vec<String> = v["bylines"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|b| jstr(b, &["renderedRepresentation"]))
        .map(|b| b.trim_start_matches("By ").to_string())
        .collect();
    Ok(Media {
        id: id.to_string(),
        title: jstr(v, &["promotionalHeadline"]).unwrap_or_else(|| id.to_string()),
        extractor: "nytimes".into(),
        webpage_url: format!("https://www.nytimes.com/video/{id}"),
        description: jstr(v, &["summary"]),
        uploader: (!byline.is_empty()).then(|| byline.join(", ")),
        duration: jnum(v, &["duration"]).map(|d| d / 1000.0).filter(|d| *d > 0.0),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnail: thumbnails.iter().max_by_key(|t| t.width.unwrap_or(0)).map(|t| t.url.clone()),
        thumbnails,
        formats,
        ..Default::default()
    })
}

async fn video(http: &Http, id: &str) -> Result<Extracted> {
    let body = json!({"query": QUERY, "variables": {"id": video_uri(id)}});
    let headers = [
        ("Nyt-App-Type", "vhs"),
        ("Nyt-App-Version", "v3.52.21"),
        ("Nyt-Token", TOKEN),
        ("Origin", "https://nytimes.com"),
    ];
    let r = http.post_json(GRAPHQL, &body, &headers).await?;
    let v = r.pointer("/data/video").filter(|v| v.is_object()).ok_or_else(|| ExtractError::unavailable("New York Times: no such video"))?;
    Ok(Extracted::Video(media_from(v, id)?))
}

/// An article's media blocks: (video id, None) for a video, (id, Some(file)) for audio.
fn article_media(html: &str) -> Vec<(String, Option<String>)> {
    let Some(at) = html.find("window.__preloadedData") else { return Vec::new() };
    // The blob is JavaScript: `undefined` stands where JSON has `null`.
    let rest = html[at..].replacen("window.__preloadedData", "", 1).replace(":undefined", ":null");
    let Some(data) = json_at(&rest, rest.find('{').unwrap_or(0)) else { return Vec::new() };
    let mut blocks = Vec::new();
    find_objects_with(&data, "__typename", &mut blocks);
    let mut out: Vec<(String, Option<String>)> = Vec::new();
    for b in blocks {
        let item = match jstr(b, &["__typename"]).as_deref() {
            Some("Video") => jstr(b, &["sourceId"]).filter(|s| s.chars().all(|c| c.is_ascii_digit())).map(|s| (s, None)),
            Some("Audio") => jstr(b, &["fileUrl"]).map(|f| (jstr(b, &["sourceId"]).unwrap_or_else(|| f.clone()), Some(f))),
            _ => None,
        };
        if let Some(i) = item {
            if !out.iter().any(|o| o.0 == i.0) {
                out.push(i);
            }
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(id) = video_id(url) {
        return video(http, &id).await;
    }
    if let Some((guide, id)) = cooking(url) {
        return cooking_extract(http, url, guide, &id).await;
    }
    let (page_url, html) = http.get_text(url, &[]).await?;
    let title = html_title(&html).map(|t| t.trim_end_matches(" - The New York Times").to_string()).unwrap_or_default();
    let media = article_media(&html);
    let entry = |(id, file): (String, Option<String>)| match file {
        Some(f) => Entry { url: f, id: Some(id), ..Default::default() },
        None => Entry { url: format!("https://www.nytimes.com/video/{id}"), id: Some(id), ..Default::default() },
    };
    match media.len() {
        0 => Err(ExtractError::unavailable("New York Times: no video or audio in this article")),
        1 => {
            let (id, file) = media.into_iter().next().unwrap();
            match file {
                None => video(http, &id).await,
                Some(f) => Ok(Extracted::Video(Media {
                    id,
                    title,
                    extractor: "nytimes:article".into(),
                    webpage_url: page_url,
                    formats: vec![Format::http("audio", &f, url_ext(&f).as_deref().unwrap_or("mp3")).audio_only("mp3")],
                    ..Default::default()
                })),
            }
        }
        _ => Ok(Extracted::Playlist(Playlist {
            id: path_parts(&page_url).last().map(|s| s.trim_end_matches(".html").to_string()).unwrap_or_default(),
            title,
            extractor: "nytimes:article".into(),
            webpage_url: page_url,
            uploader: None,
            entries: media.into_iter().map(entry).collect(),
        })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_uris_and_renditions() {
        assert_eq!(
            video_id("http://www.nytimes.com/video/opinion/100000002847155/verbatim-what-is-a-photocopier.html?playlistId=1").as_deref(),
            Some("100000002847155")
        );
        assert_eq!(video_id("https://graphics8.nytimes.com/bcvideo/1.0/iframe/embed.html?videoId=100000002847155").as_deref(), Some("100000002847155"));
        assert!(is_article("https://www.nytimes.com/2023/12/02/business/media/netflix-squid-game-challenge.html"));
        assert!(!is_article("https://www.nytimes.com/2023/12/02/podcasts/x.html"));
        // Checked against NYT's own id-to-uri (and Python's uuid.uuid5).
        assert_eq!(video_uri("100000002847155"), "nyt://video/88a5c80d-0382-575f-a377-8e6e7d63eb60");
        let v = serde_json::json!({"promotionalHeadline": "Verbatim", "duration": 419000, "firstPublished": "2014-04-28T00:48:52.000Z",
            "renditions": [{"type": "video_1080p_mp4", "width": 1920, "height": 1080, "url": "https://vp.nyt.com/a_1080p.mp4", "bitrate": 3700000},
                           {"type": "thumbs", "url": "https://vp.nyt.com/t.jpg"},
                           {"type": "video_1080p_synd_mov", "url": "https://vp.nyt.com/a.mov", "bitrate": 12000000},
                           {"type": "dash", "url": "https://vp.nyt.com/a.mpd"}]});
        let m = media_from(&v, "100000002847155").unwrap();
        assert_eq!(m.formats.iter().map(|f| f.format_id.as_str()).collect::<Vec<_>>(), vec!["video_1080p_mp4", "video_1080p_synd_mov"]);
        assert_eq!((m.duration, m.upload_date.as_deref()), (Some(419.0), Some("20140428")));
        let html = r#"<script>window.__preloadedData = {"initialData":{"data":{"article":{"sprinkledBody":{"content":[
            {"ledeMedia":{"media":{"__typename":"Video","sourceId":"100000010145263","x":undefined}}},
            {"media":{"__typename":"Audio","sourceId":"a1","fileUrl":"https://static01.nyt.com/a.mp3"}}]}}}}};</script>"#;
        assert_eq!(
            article_media(html),
            vec![("100000010145263".to_string(), None), ("a1".to_string(), Some("https://static01.nyt.com/a.mp3".to_string()))]
        );
    }

    #[test]
    fn cooking_pages() {
        assert_eq!(cooking("https://cooking.nytimes.com/guides/13-how-to-cook-a-turkey"), Some((true, "13-how-to-cook-a-turkey".into())));
        assert_eq!(cooking("https://cooking.nytimes.com/recipes/1017817-cranberry-curd-tart"), Some((false, "1017817".into())));
        assert!(matches("https://cooking.nytimes.com/recipes/1019516-overnight-oats"));
        assert!(!matches("https://cooking.nytimes.com/"));
        let html = r#"<div data-video-player-id="100000005835845"></div><li class="video-item card" data-video-id="111"></li>
            <li data-video-id="222" class="video-item"></li><li class="video-item" data-video-id="111"></li>"#;
        assert_eq!(guide_videos(html), (Some("100000005835845".into()), vec!["111".into(), "222".into()]));
        let r = serde_json::json!({"id": 1017817, "title": "Cranberry Curd Tart", "publishedAt": 1447804800,
            "videoSrc": "https://vp.nyt.com/a/hls.m3u8", "contentAttribution": {"cardByline": "David Tanis"},
            "image": {"crops": {"recipe": ["https://static01.nyt.com/a.jpg"]}}});
        let m = recipe_media(&r, "1017817", "https://cooking.nytimes.com/recipes/1017817").unwrap();
        assert_eq!((m.id.as_str(), m.upload_date.as_deref(), m.uploader.as_deref()), ("1017817", Some("20151118"), Some("David Tanis")));
    }
}
