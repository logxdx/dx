//! The Washington Post: video links (`washingtonpost.com/video/.../<uuid>`, `/video/c/embed/<uuid>`,
//! `/posttv/.../<uuid>_video.html`) through Arc Publishing's video API, which needs no page; articles, whose players
//! name the videos' ids, become a playlist of them.

use crate::extract::util::{date_from_unix, host, jnum, json_after_re, jstr, meta, path_parts, unix_from_iso, url_ext};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle, Thumbnail};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

const API: &str = "https://video-api-cdn.washpost.arcpublishing.com/api/v1/ansvideos/findByUuid?uuid=";

fn uuid_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}").unwrap())
}

/// The video id of a video link.
fn video_uuid(url: &str) -> Option<String> {
    let p = path_parts(url);
    if !matches!(p.first().map(String::as_str), Some("video" | "posttv")) {
        return None;
    }
    uuid_re().find(p.last()?).map(|m| m.as_str().to_string())
}

pub fn matches(url: &str) -> bool {
    host(url) == "washingtonpost.com" && path_parts(url).len() >= 2
}

fn formats_from(v: &Value) -> Vec<Format> {
    let streams: Vec<&Value> = v["streams"].as_array().map(|a| a.iter().collect()).unwrap_or_default();
    let has_master = streams.iter().any(|s| jstr(s, &["stream_type"]).as_deref() == Some("hls"));
    let mut out: Vec<Format> = Vec::new();
    for s in streams {
        let Some(u) = jstr(s, &["url"]).filter(|u| u.starts_with("http")) else { continue };
        if out.iter().any(|f| f.url == u) {
            continue;
        }
        let kind = jstr(s, &["stream_type"]).unwrap_or_default();
        let br = jnum(s, &["bitrate"]).filter(|b| *b > 0.0);
        match kind.as_str() {
            "hls" => out.push(Format::hls("hls", &u)),
            // One rendition's HLS playlist: the master lists them all.
            "ts" if has_master => {}
            "ts" => out.push(Format::hls(&format!("hls-{}", br.unwrap_or(0.0) as u64), &u)),
            "mp4" => {
                let mut f = Format::http(&format!("mp4-{}", br.unwrap_or(0.0) as u64), &u, url_ext(&u).as_deref().unwrap_or("mp4"));
                f.tbr = br;
                f.width = jnum(s, &["width"]).map(|x| x as u32);
                f.height = jnum(s, &["height"]).map(|x| x as u32);
                f.filesize = jnum(s, &["filesize"]).map(|x| x as u64);
                out.push(f);
            }
            _ => {}
        }
    }
    out
}

fn media_from(v: &Value, id: &str) -> Result<Media> {
    let formats = formats_from(v);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Washington Post: this video has no playable stream"));
    }
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for s in v.pointer("/subtitles/urls").and_then(Value::as_array).into_iter().flatten() {
        let Some(u) = jstr(s, &["url"]) else { continue };
        let ext = match jstr(s, &["format"]).unwrap_or_default().as_str() {
            "WEB_VTT" => "vtt",
            "SRT" => "srt",
            "DFXP" => "dfxp",
            _ => continue,
        };
        subtitles.entry("en".into()).or_default().push(Subtitle { url: u, ext: ext.into(), name: None });
    }
    let ts = jstr(v, &["first_publish_date"]).or_else(|| jstr(v, &["created_date"])).and_then(|d| unix_from_iso(&d));
    let thumb = jstr(v, &["promo_image", "url"]);
    let canonical = jstr(v, &["canonical_url"]).map(|c| if c.starts_with('/') { format!("https://www.washingtonpost.com/video{c}") } else { c });
    Ok(Media {
        id: id.to_string(),
        title: jstr(v, &["headlines", "basic"]).unwrap_or_else(|| id.to_string()),
        extractor: "washingtonpost".into(),
        webpage_url: canonical.unwrap_or_else(|| format!("https://www.washingtonpost.com/video/c/video/{id}")),
        description: jstr(v, &["subheadlines", "basic"]).or_else(|| jstr(v, &["description", "basic"])),
        duration: jnum(v, &["duration"]).map(|d| d / 1000.0).filter(|d| *d > 0.0),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        is_live: (jstr(v, &["status"]).as_deref() == Some("live")).then_some(true),
        thumbnails: thumb.clone().map(|url| vec![Thumbnail { url, width: None, height: None }]).unwrap_or_default(),
        thumbnail: thumb,
        subtitles,
        formats,
        ..Default::default()
    })
}

async fn video(http: &Http, id: &str) -> Result<Extracted> {
    let v = http.get_json(&format!("{API}{id}"), &[]).await?;
    let item = v.get(0).ok_or_else(|| ExtractError::unavailable("Washington Post: no such video"))?;
    Ok(Extracted::Video(media_from(item, id)?))
}

/// The video ids an article's players name: `data-uuid` / `data-video-uuid` attributes, then the Next.js data's
/// video elements.
fn article_videos(html: &str) -> Vec<String> {
    static ATTR: OnceLock<Regex> = OnceLock::new();
    let attr = ATTR.get_or_init(|| Regex::new(r#"(?:posttv-video-embed[^>]*?data-uuid=|data-video-uuid=)"([0-9a-f-]{36})""#).unwrap());
    let mut ids: Vec<String> = attr.captures_iter(html).map(|c| c[1].to_string()).collect();
    static NEXT: OnceLock<Regex> = OnceLock::new();
    let marker = NEXT.get_or_init(|| Regex::new(r#"<script[^>]+id="__NEXT_DATA__"[^>]*>"#).unwrap());
    if let Some(next) = json_after_re(html, marker) {
        for el in next.pointer("/props/pageProps/globalContent/content_elements").and_then(Value::as_array).into_iter().flatten() {
            if jstr(el, &["type"]).as_deref() == Some("video") {
                ids.extend(jstr(el, &["_id"]));
            }
        }
    }
    let mut seen = std::collections::HashSet::new();
    ids.retain(|i| seen.insert(i.clone()));
    ids
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(id) = video_uuid(url) {
        return video(http, &id).await;
    }
    // The site's bot manager resets the HTTP/2 stream of clients it doesn't take for a browser; the video links
    // above need no page and still work.
    let (page_url, html) = match http.get_text(url, &[]).await {
        Err(e) if e.code == "NETWORK" && e.message.contains("http2") => return Err(ExtractError::blocked("www.washingtonpost.com")),
        other => other?,
    };
    let ids = article_videos(&html);
    match ids.as_slice() {
        [] => super::generic::extract(http, &page_url).await,
        [one] => video(http, one).await,
        _ => Ok(Extracted::Playlist(Playlist {
            id: path_parts(&page_url).last().cloned().unwrap_or_default(),
            title: meta(&html, &["og:title"]).unwrap_or_default(),
            extractor: "washingtonpost:article".into(),
            webpage_url: page_url,
            uploader: None,
            entries: ids
                .into_iter()
                .map(|id| Entry { url: format!("https://www.washingtonpost.com/video/c/video/{id}"), id: Some(id), ..Default::default() })
                .collect(),
        })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links_streams_and_articles() {
        let id = "480ba4ee-1ec7-11e6-82c2-a7dcb313287d";
        assert_eq!(video_uuid(&format!("https://www.washingtonpost.com/video/c/video/{id}")).as_deref(), Some(id));
        assert_eq!(
            video_uuid(&format!("https://www.washingtonpost.com/video/world/egypt-finds-belongings/2016/05/20/{id}_video.html")).as_deref(),
            Some(id)
        );
        assert_eq!(video_uuid("https://www.washingtonpost.com/nation/2021/08/05/dixie-river-fire-california-climate/"), None);
        assert!(matches("https://www.washingtonpost.com/nation/2021/08/05/dixie-river-fire-california-climate/"));
        let v = json!({"headlines": {"basic": "Egypt"}, "duration": 57000.0, "created_date": "2016-05-20T20:13:07Z", "streams": [
            {"stream_type": "mp4", "bitrate": 5400.0, "width": 1920.0, "height": 1080.0, "url": "https://c/a_5400.mp4"},
            {"stream_type": "ts", "bitrate": 160.0, "url": "https://c/a_160.m3u8"},
            {"stream_type": "hls", "url": "https://c/master.m3u8"},
            {"stream_type": "smil", "url": "https://c/a.smil"}],
            "subtitles": {"urls": [{"format": "WEB_VTT", "url": "https://c/t.vtt"}, {"format": "RAW_TEXT", "url": "https://c/t.txt"}]}});
        let m = media_from(&v, id).unwrap();
        assert_eq!(m.formats.iter().map(|f| f.format_id.as_str()).collect::<Vec<_>>(), vec!["mp4-5400", "hls"]);
        assert_eq!((m.duration, m.upload_date.as_deref()), (Some(57.0), Some("20160520")));
        assert_eq!(m.subtitles["en"].len(), 1);
        let html = format!(r#"<div class="posttv-video-embed" data-uuid="{id}"></div>"#);
        assert_eq!(article_videos(&html), vec![id]);
    }
}
