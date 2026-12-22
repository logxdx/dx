//! CBS News: video pages (`cbsnews.com/video/<slug>`, the local stations' `cbsnews.com/<city>/video/<slug>`), read
//! from the page's `CBSNEWS.defaultPayload`; articles (`/news/<slug>`), whose players are `cbsnews.com/embed/video/`
//! links carrying their video's data packed (raw DEFLATE, base64) in the fragment; and those embed links themselves.
//! The 24-hour streams (`cbsnews.com/live/`, `cbsnews.com/<city>/live/`) come from the live rundown feed.

use crate::extract::sites::anvato;
use crate::extract::util::{base64_decode, date_from_unix, html_unescape, host, jnum, json_after, jstr, meta, path_parts};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Protocol, Result, Subtitle, Thumbnail};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::Read;
use std::sync::OnceLock;

/// The Anvato access key CBS News's player uses.
const ANVACK: &str = "5VD6Eyd6djewbCmNwBFnsJj17YAvGRwl";

pub fn matches(url: &str) -> bool {
    if host(url) != "cbsnews.com" {
        return false;
    }
    if is_embed(url) || live_edition(url).is_some() {
        return true;
    }
    let p = path_parts(url);
    // `/video/<slug>`, `/news/<slug>`, `/<city>/video/<slug>`, `/<city>/live/video/<slug>`, `/<city>/news/<slug>`.
    p.iter().position(|s| s == "video" || s == "news").is_some_and(|i| i + 1 < p.len() && i <= 2)
}

/// The local stations and the edition codes of their live streams (Atlanta has none).
const LOCALES: &[(&str, &str)] = &[
    ("atlanta", ""),
    ("baltimore", "BAL"),
    ("boston", "BOS"),
    ("chicago", "CHI"),
    ("colorado", "DEN"),
    ("detroit", "DET"),
    ("losangeles", "LA"),
    ("miami", "MIA"),
    ("minnesota", "MIN"),
    ("newyork", "NY"),
    ("philadelphia", "PHI"),
    ("pittsburgh", "PIT"),
    ("sacramento", "SAC"),
    ("sanfrancisco", "SF"),
    ("texas", "DAL"),
];

/// The live stream a `cbsnews.com/live/` or `cbsnews.com/<city>/live/` link names: `CBSN-US`, `CBSN-LA`, ... (empty
/// for a station without one).
fn live_edition(url: &str) -> Option<String> {
    let p = path_parts(url);
    match p.as_slice() {
        [l] if l == "live" => Some("CBSN-US".into()),
        [city, l] if l == "live" => LOCALES.iter().find(|(c, _)| c == city).map(|(_, e)| if e.is_empty() { String::new() } else { format!("CBSN-{e}") }),
        _ => None,
    }
}

/// CBS News's 24-hour streams (national and local): the current rundown names the HLS link.
async fn live(http: &Http, url: &str, edition: &str) -> Result<Extracted> {
    if edition.is_empty() {
        return Err(ExtractError::unavailable("CBS News: this station has no livestream"));
    }
    let d = http.get_json(&format!("https://feeds-cbsn.cbsnews.com/2.0/rundown/?partner=cbsnsite&edition={edition}&type=live"), &[]).await?;
    let data = d.pointer("/navigation/data/0").cloned().unwrap_or(Value::Null);
    Ok(Extracted::Video(live_media(&data, edition, url)?))
}

fn live_media(data: &Value, edition: &str, url: &str) -> Result<Media> {
    let src = jstr(data, &["videoUrlDAI"])
        .or_else(|| jstr(data, &["videoUrl", "base"]))
        .filter(|u| u.starts_with("http"))
        .ok_or_else(|| ExtractError::unavailable(format!("CBS News: {edition} is not live right now")))?;
    let thumb = jstr(data, &["images", "thumbnail_url_hd"]);
    Ok(Media {
        id: edition.to_string(),
        title: jstr(data, &["headline"]).unwrap_or_else(|| edition.to_string()),
        extractor: "cbsnews:live".into(),
        webpage_url: url.to_string(),
        description: jstr(data, &["rundown_slug"]),
        is_live: Some(true),
        thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), width: None, height: None }).collect(),
        thumbnail: thumb,
        formats: vec![Format::hls("hls", &src)],
        ..Default::default()
    })
}

fn is_embed(url: &str) -> bool {
    url.contains("/embed/video") && url.contains('#')
}

fn percent_decode(s: &str) -> String {
    url::form_urlencoded::parse(format!("x={}", s.replace('+', "%2B")).as_bytes())
        .next()
        .map(|(_, v)| v.into_owned())
        .unwrap_or_else(|| s.to_string())
}

/// The data an embed link's fragment packs: URL-encoded base64 of raw DEFLATE of JSON.
fn embed_data(url: &str) -> Option<Value> {
    let frag = url.split_once('#')?.1;
    let packed = base64_decode(&percent_decode(frag))?;
    let mut json = String::new();
    flate2::read::DeflateDecoder::new(packed.as_slice()).read_to_string(&mut json).ok()?;
    serde_json::from_str(&json).ok()
}

/// A payload item (one video) as a video.
fn media_from(item: &Value, page_url: &str) -> Result<Media> {
    let src = jstr(item, &["video"]).or_else(|| jstr(item, &["video2"])).filter(|u| u.starts_with("http"));
    let Some(src) = src else {
        return Err(ExtractError::unavailable("CBS News: this video is no longer available"));
    };
    let mime = jstr(item, &["format"]).unwrap_or_default();
    let f = if mime.contains("mpegurl") || src.contains(".m3u8") { Format::hls("hls", &src) } else { Format::http("mp4", &src, "mp4") };
    let id = jstr(item, &["mpxRefId"]).or_else(|| jstr(item, &["id"])).unwrap_or_else(|| path_parts(page_url).last().cloned().unwrap_or_default());
    let ts = jnum(item, &["timestamp"]).map(|t| (t / 1000.0) as i64);
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    if let Some(c) = jstr(item, &["captions"]).filter(|c| c.starts_with("http")) {
        subtitles.insert("en".into(), vec![Subtitle { url: c, ext: "dfxp".into(), name: None }]);
    }
    let thumb = jstr(item, &["images", "hd"]).or_else(|| jstr(item, &["images", "sd"]));
    let live = jstr(item, &["type"]).as_deref() == Some("live");
    Ok(Media {
        id: id.clone(),
        title: jstr(item, &["fulltitle"]).or_else(|| jstr(item, &["title"])).unwrap_or(id),
        extractor: "cbsnews".into(),
        webpage_url: jstr(item, &["url"]).unwrap_or_else(|| page_url.to_string()),
        description: jstr(item, &["dek"]),
        duration: jnum(item, &["duration"]).filter(|d| *d > 0.0),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        is_live: live.then_some(true),
        thumbnails: thumb.clone().map(|url| vec![Thumbnail { url, width: None, height: None }]).unwrap_or_default(),
        thumbnail: thumb,
        subtitles,
        formats: vec![f],
        ..Default::default()
    })
}

/// The `cbsnews.com/embed/video/...#...` players in an article, in page order.
fn article_embeds(html: &str) -> Vec<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r##"<iframe[^>]+data-src="((?:https?:)?//(?:www\.)?cbsnews\.com/embed/video/[^"#]*#[^"]+)""##).unwrap());
    let mut out: Vec<String> = Vec::new();
    for c in re.captures_iter(html) {
        let u = html_unescape(&c[1]);
        let u = if u.starts_with("//") { format!("https:{u}") } else { u };
        if !out.contains(&u) {
            out.push(u);
        }
    }
    out
}

fn embed_item(url: &str) -> Option<Value> {
    embed_data(url)?.pointer("/video/items/0").cloned()
}

/// The Anvato id CBS's HLS playlist names (`anvato-<id>-...`), if its video comes from Anvato.
fn anvato_id(manifest: &str) -> Option<String> {
    let at = manifest.find("anvato-")? + "anvato-".len();
    let id: String = manifest[at..].chars().take_while(|c| c.is_ascii_digit()).collect();
    (!id.is_empty()).then_some(id)
}

/// The video of a payload item. CBS's HLS is re-encoded from Anvato's and keeps its audio as a separate packed-AAC
/// rendition; Anvato's own ladder has the sound muxed in, so it is used when the playlist names an Anvato id (as
/// yt-dlp does), with CBS's metadata kept.
async fn video(http: &Http, item: &Value, page_url: &str) -> Result<Media> {
    let mut m = media_from(item, page_url)?;
    let Some(f) = m.formats.first().filter(|f| f.protocol == Protocol::M3u8) else { return Ok(m) };
    let Ok((_, manifest)) = http.get_text(&f.url, &[]).await else { return Ok(m) };
    let Some(aid) = anvato_id(&manifest) else { return Ok(m) };
    if let Ok(a) = anvato::media(http, ANVACK, &aid, Some("default")).await {
        m.formats = a.formats;
        m.subtitles.extend(a.subtitles);
        m.thumbnail = m.thumbnail.or(a.thumbnail);
        m.duration = m.duration.or(a.duration);
    }
    Ok(m)
}

/// The Anvato players (`w3.mp.lura.live/.../anvload.html?key=...`) a local station's article embeds.
fn anvato_players(html: &str) -> Vec<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"<iframe[^>]+\bdata-src="(https?://w3\.mp\.lura\.live/player/prod/v3/anvload\.html\?key=[^"]+)""#).unwrap());
    re.captures_iter(html).map(|c| html_unescape(&c[1])).filter(|u| anvato::matches(u)).collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(edition) = live_edition(url) {
        return live(http, url, &edition).await;
    }
    if is_embed(url) {
        let item = embed_item(url).ok_or_else(|| ExtractError::parse("CBS News: can't read the embed's video data"))?;
        return Ok(Extracted::Video(video(http, &item, url).await?));
    }
    let (page_url, html) = http.get_text(url, &[]).await?;
    let mut embeds = article_embeds(&html);
    if embeds.is_empty() && !html.contains("\"video\":\"http") {
        embeds = anvato_players(&html);
    }
    if !embeds.is_empty() {
        if let [one] = embeds.as_slice() {
            if anvato::matches(one) {
                return Ok(Extracted::Url { url: one.clone() });
            }
            let item = embed_item(one).ok_or_else(|| ExtractError::parse("CBS News: can't read the embed's video data"))?;
            return Ok(Extracted::Video(video(http, &item, &page_url).await?));
        }
        let entries = embeds
            .into_iter()
            .map(|u| {
                let item = embed_item(&u);
                let title = item.as_ref().and_then(|i| jstr(i, &["fulltitle"]).or_else(|| jstr(i, &["title"])));
                let duration = item.as_ref().and_then(|i| jnum(i, &["duration"]));
                Entry { url: u, title, duration, ..Default::default() }
            })
            .collect();
        return Ok(Extracted::Playlist(Playlist {
            id: path_parts(&page_url).last().cloned().unwrap_or_default(),
            title: meta(&html, &["og:title", "twitter:title"]).unwrap_or_default(),
            extractor: "cbsnews".into(),
            webpage_url: page_url,
            uploader: None,
            entries,
        }));
    }
    let payload = json_after(&html, "CBSNEWS.defaultPayload =").or_else(|| json_after(&html, "CBSNEWS.defaultPayload="));
    match payload.as_ref().and_then(|p| p.pointer("/items/0")) {
        Some(item) => Ok(Extracted::Video(video(http, item, &page_url).await?)),
        None => Err(ExtractError::unavailable("CBS News: no video on this page")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn live_streams() {
        assert_eq!(live_edition("https://www.cbsnews.com/live/").as_deref(), Some("CBSN-US"));
        assert_eq!(live_edition("https://www.cbsnews.com/losangeles/live/").as_deref(), Some("CBSN-LA"));
        assert_eq!(live_edition("https://www.cbsnews.com/atlanta/live").as_deref(), Some(""));
        assert_eq!(live_edition("https://www.cbsnews.com/nowhere/live/"), None);
        assert!(matches("https://www.cbsnews.com/live"));
        let d = serde_json::json!({"headline": "Doctors convicted", "rundown_slug": "TUES", "videoUrlDAI": "https://dai.google.com/linear/hls/event/K/master.m3u8",
            "images": {"thumbnail_url_hd": "https://a/t.jpg"}});
        let m = live_media(&d, "CBSN-US", "https://www.cbsnews.com/live/").unwrap();
        assert_eq!((m.id.as_str(), m.is_live, m.formats[0].format_id.as_str()), ("CBSN-US", Some(true), "hls"));
        assert!(live_media(&Value::Null, "CBSN-LA", "u").is_err());
    }

    #[test]
    fn links_payload_and_packed_embeds() {
        assert!(matches("https://www.cbsnews.com/video/will-there-be-baseball-next-season/"));
        assert!(matches("https://www.cbsnews.com/newyork/video/4-children-kidnapped-in-rockaway-beach-police-say/"));
        assert!(matches("https://www.cbsnews.com/news/ai-export-controls-nvidia-congress/"));
        assert!(!matches("https://www.cbsnews.com/"));
        // Pack a payload the way CBS's embed links do.
        let json = r#"{"video":{"items":[{"mpxRefId":"bdf5c2ad","fulltitle":"More staffers","duration":302,"timestamp":1797887280000,
            "format":"application/x-mpegURL","video":"https://prod.vodvideo.cbsnews.com/x/master.m3u8","captions":"https://a/c.adb_xml"}]}}"#;
        let mut z = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        z.write_all(json.as_bytes()).unwrap();
        let b64 = b64(&z.finish().unwrap());
        let url = format!("https://www.cbsnews.com/embed/video/?v=1#{}", b64.replace('+', "%2B").replace('/', "%2F"));
        assert!(matches(&url));
        let m = media_from(&embed_item(&url).unwrap(), &url).unwrap();
        assert_eq!((m.id.as_str(), m.title.as_str(), m.duration), ("bdf5c2ad", "More staffers", Some(302.0)));
        assert_eq!(m.upload_date.as_deref(), Some("20261221"));
        assert_eq!(m.formats[0].format_id, "hls");
        let html = format!(r#"<iframe class="x" data-src="{}"></iframe>"#, url.replace('&', "&amp;"));
        assert_eq!(article_embeds(&html), vec![url]);
        let manifest = "#EXT-X-MEDIA:TYPE=AUDIO,URI=\"anvato-6889098-4_children_en-US_5060419_aac_128/stream.m3u8\"";
        assert_eq!(anvato_id(manifest).as_deref(), Some("6889098"));
        assert_eq!(anvato_id("#EXTM3U"), None);
    }

    fn b64(b: &[u8]) -> String {
        const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut s = String::new();
        for ch in b.chunks(3) {
            let n = (ch[0] as u32) << 16 | (*ch.get(1).unwrap_or(&0) as u32) << 8 | *ch.get(2).unwrap_or(&0) as u32;
            for i in 0..4 {
                if i <= ch.len() {
                    s.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
                } else {
                    s.push('=');
                }
            }
        }
        s
    }
}
