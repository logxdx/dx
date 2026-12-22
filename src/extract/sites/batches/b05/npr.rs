//! NPR stories (`npr.org/[sections/<s>/]YYYY/MM/DD/<id>/<slug>`): the audio segments (`data-audio`) and videos
//! (`data-jwplayer`, or the JSON-LD `VideoObject`) the story page carries. One item is a video; several are a playlist
//! whose entries point back at the page (`#dx-item=<id>`). The old `api.npr.org` query API yt-dlp used is retired.

use super::common::{item_link, search_html, split_item};
use crate::extract::util::{base64_decode, date_from_unix, host, html_unescape, json_ld, jstr, ju64, meta, path_parts, unix_from_iso, url_ext};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

pub fn matches(url: &str) -> bool {
    story_id(url).is_some()
}

fn story_id(url: &str) -> Option<String> {
    if host(url) != "npr.org" {
        return None;
    }
    let p = path_parts(url);
    let p: &[String] = if p.first().map(String::as_str) == Some("sections") { p.get(2..)? } else { &p };
    let num = |s: &String, n: usize| s.len() == n && s.chars().all(|c| c.is_ascii_digit());
    if p.len() < 4 || !num(&p[0], 4) || !num(&p[1], 2) || !num(&p[2], 2) {
        return None;
    }
    let id = &p[3];
    // `1084896560`, or the newer `nx-s1-5012345` / `g-s1-12345` ids.
    let ok = id.chars().all(|c| c.is_ascii_digit()) || id.contains("-s1-") && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    ok.then(|| id.clone())
}

struct Item {
    id: String,
    title: Option<String>,
    duration: Option<f64>,
    thumbnail: Option<String>,
    formats: Vec<Format>,
}

/// The JSON objects in the page's `attr='{...}'` attributes.
fn attr_json(html: &str, attr: &str) -> Vec<Value> {
    let re = Regex::new(&format!(r#"{attr}='([^']+)'|{attr}="([^"]+)""#)).unwrap();
    re.captures_iter(html)
        .filter_map(|c| c.get(1).or(c.get(2)))
        .filter_map(|m| serde_json::from_str(&html_unescape(m.as_str())).ok())
        .collect()
}

/// An `audioUrl`, which the page sometimes base64-encodes.
fn audio_url(raw: &str) -> Option<String> {
    if raw.starts_with("http") {
        return Some(raw.to_string());
    }
    let dec = String::from_utf8(base64_decode(raw)?).ok()?;
    dec.starts_with("http").then_some(dec)
}

fn format_for(url: &str, id: &str) -> Format {
    match url_ext(url).as_deref() {
        Some("m3u8") => Format::hls(id, url),
        Some("mp3") => Format::http(id, url, "mp3").audio_only("mp3"),
        Some(e) => Format::http(id, url, e),
        None => Format::http(id, url, "mp4"),
    }
}

fn items_from(html: &str) -> Vec<Item> {
    let mut out: Vec<Item> = Vec::new();
    for a in attr_json(html, "data-audio") {
        if a.get("available").and_then(Value::as_bool) == Some(false) {
            continue;
        }
        let Some(u) = jstr(&a, &["audioUrl"]).as_deref().and_then(audio_url) else { continue };
        let uid = jstr(&a, &["uid"]).unwrap_or_else(|| u.clone());
        let id = uid.rsplit(':').next().unwrap_or(&uid).to_string();
        if out.iter().any(|i| i.id == id) {
            continue;
        }
        out.push(Item {
            id,
            title: jstr(&a, &["title"]),
            duration: ju64(&a, &["duration"]).map(|d| d as f64),
            thumbnail: None,
            formats: vec![format_for(&u, "mp3")],
        });
    }
    static MEDIA: OnceLock<Regex> = OnceLock::new();
    let media_re = MEDIA.get_or_init(|| Regex::new(r"[?&]mediaId=(\d+)").unwrap());
    for v in attr_json(html, "data-jwplayer") {
        let formats: Vec<Format> = v["sources"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|s| jstr(s, &["file"]))
            .enumerate()
            .map(|(i, u)| format_for(&u, if url_ext(&u).as_deref() == Some("m3u8") { "hls" } else if i == 0 { "http" } else { "http-2" }))
            .collect();
        if formats.is_empty() {
            continue;
        }
        let id = jstr(&v, &["embedLink"])
            .and_then(|l| media_re.captures(&l).map(|c| c[1].to_string()))
            .unwrap_or_else(|| format!("video{}", out.len() + 1));
        out.push(Item { id, title: jstr(&v, &["title"]), duration: None, thumbnail: jstr(&v, &["image"]), formats });
    }
    out
}

/// The JSON-LD `VideoObject` of the story (`subjectOf`), as (name, embedUrl, thumbnail, upload date).
fn ld_video(html: &str) -> Option<(Option<String>, String, Option<String>, Option<String>)> {
    for ld in json_ld(html) {
        for v in ld["subjectOf"].as_array().into_iter().flatten().chain(std::iter::once(&ld)) {
            if v["@type"] == "VideoObject" {
                if let Some(u) = jstr(v, &["embedUrl"]).or_else(|| jstr(v, &["contentUrl"])) {
                    return Some((jstr(v, &["name"]), u, jstr(v, &["thumbnailUrl"]), jstr(v, &["uploadDate"])));
                }
            }
        }
    }
    None
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (page_url, want) = split_item(url);
    let sid = story_id(&page_url).ok_or_else(|| ExtractError::unsupported(url))?;
    // NPR's CDN (Akamai) answers 403 to clients its bot manager doesn't trust, which dx doesn't work around.
    let (_, html) = http
        .get_text(&page_url, &[])
        .await
        .map_err(|e| if e.code == "HTTP_FORBIDDEN" { ExtractError::blocked("npr.org") } else { e })?;
    let story_title = meta(&html, &["og:title"])
        .or_else(|| search_html(&html, &[r"(?s)<title>(.*?)</title>"]).map(|t| t.trim_end_matches(" : NPR").to_string()))
        .unwrap_or_else(|| sid.clone());
    let mut items = items_from(&html);
    let ld = ld_video(&html);
    let ts = ld.as_ref().and_then(|l| l.3.as_deref()).and_then(unix_from_iso);
    let ld_title = ld.as_ref().and_then(|l| l.0.clone());
    if !items.iter().any(|i| i.formats.iter().any(Format::has_video)) {
        if let Some((name, u, thumb, _)) = ld.clone() {
            if !items.iter().any(|i| i.formats.iter().any(|f| f.url == u)) {
                items.push(Item { id: format!("{sid}-video"), title: name, duration: None, thumbnail: thumb, formats: vec![format_for(&u, "hls")] });
            }
        }
    }
    let to_media = |it: Item, single: bool| {
        let is_video = it.formats.iter().any(Format::has_video);
        // A video's player config has no title of its own: the story's (or the JSON-LD video's) is it.
        let title = if is_video { it.title.or_else(|| ld_title.clone()) } else { it.title }.unwrap_or_else(|| story_title.clone());
        Media {
            id: it.id,
            title,
            extractor: "npr".into(),
            webpage_url: page_url.clone(),
            duration: it.duration,
            thumbnail: it.thumbnail.or_else(|| meta(&html, &["og:image"])),
            description: if single { meta(&html, &["og:description", "description"]) } else { None },
            timestamp: ts,
            upload_date: ts.map(date_from_unix),
            formats: it.formats,
            ..Default::default()
        }
    };
    if let Some(w) = want {
        let it = items.into_iter().find(|i| i.id == w).ok_or_else(|| ExtractError::unavailable(format!("NPR: item {w} is not on this page")))?;
        return Ok(Extracted::Video(to_media(it, true)));
    }
    match items.len() {
        0 => Err(ExtractError::unavailable("NPR: this story has no audio or video")),
        1 => Ok(Extracted::Video(to_media(items.pop().unwrap(), true))),
        _ => Ok(Extracted::Playlist(Playlist {
            id: sid,
            title: story_title.clone(),
            extractor: "npr".into(),
            webpage_url: page_url.clone(),
            uploader: None,
            entries: items
                .into_iter()
                .map(|it| Entry { url: item_link(&page_url, &it.id), id: Some(it.id.clone()), title: it.title.clone(), duration: it.duration, uploader: None })
                .collect(),
        })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn story_urls() {
        assert_eq!(
            story_id("https://www.npr.org/sections/allsongs/2015/10/21/449974205/new-music-from-beach-house-chairlift-cmj-discoveries-and-more").as_deref(),
            Some("449974205")
        );
        assert_eq!(story_id("https://www.npr.org/2017/06/19/533198237/tigers-jaw-tiny-desk-concert").as_deref(), Some("533198237"));
        assert_eq!(story_id("https://www.npr.org/2024/05/01/nx-s1-4950000/some-story").as_deref(), Some("nx-s1-4950000"));
        assert!(story_id("https://www.npr.org/sections/allsongs/").is_none());
        assert!(story_id("https://www.npr.org/podcasts/510289/planet-money").is_none());
        assert!(matches(&item_link("https://www.npr.org/2017/06/19/533198237/x", "533201718")));
    }

    #[test]
    fn audio_and_video_items() {
        let h = r#"<div data-audio='{"uid":"449974205:450337809","available":true,"duration":2296,"title":"Full show","audioUrl":"https:\/\/ondemand.npr.org\/a.mp3?d=2296"}'></div>
<div data-audio='{"uid":"449974205:450325274","available":true,"duration":227,"title":"Seg 1","audioUrl":"aHR0cHM6Ly9vbmRlbWFuZC5ucHIub3JnL2Iub3BzLm1wMw=="}'></div>
<div data-audio='{"uid":"449974205:450325274","available":true,"duration":227,"title":"Seg 1","audioUrl":"aHR0cHM6Ly9vbmRlbWFuZC5ucHIub3JnL2Iub3BzLm1wMw=="}'></div>
<div data-jwplayer='{"image":"https:\/\/media.npr.org\/i.jpg","sources":[{"file":"https:\/\/cdn.jwplayer.com\/manifests\/oPrFHn10.m3u8","type":"hls"}],"embedLink":"https:\/\/www.npr.org\/embedded-video?storyId=1084896560&amp;mediaId=1086468851"}'></div>"#;
        let items = items_from(h);
        assert_eq!(items.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(), vec!["450337809", "450325274", "1086468851"]);
        assert_eq!(items[1].formats[0].url, "https://ondemand.npr.org/b.ops.mp3");
        assert!(items[1].formats[0].is_audio_only());
        assert_eq!(items[2].formats[0].format_id, "hls");
        assert_eq!(items[2].thumbnail.as_deref(), Some("https://media.npr.org/i.jpg"));
    }
}
