//! NOS (`nos.nl/video/<id>-<slug>`, `nos.nl/artikel/<id>-<slug>`, `nos.nl/<section>/artikel/...`): the videos and
//! audio clips of a page, read from its Next.js data (each clip's HLS/DASH resolver links and MP3 files). A video
//! page gives its video; an article gives a playlist of its clips (`#dx-item=<id>` picks one).

use super::common::{item_link, next_data, split_item};
use crate::extract::util::{date_from_unix, host, jnum, jstr, meta, parse_duration, path_parts, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Thumbnail};
use serde_json::Value;

/// (is a video page, numeric id).
fn page(url: &str) -> Option<(bool, String)> {
    if host(url) != "nos.nl" {
        return None;
    }
    let p = path_parts(url);
    let last = p.last()?;
    if p.len() > 3 || p.len() < 2 {
        return None;
    }
    let (id, slug) = last.split_once('-')?;
    let word = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || c == '_');
    if !(id.chars().all(|c| c.is_ascii_digit()) && !id.is_empty() && !slug.is_empty() && p[..p.len() - 1].iter().all(|s| word(s))) {
        return None;
    }
    Some((p.len() == 2 && p[0] == "video", id.to_string()))
}

pub fn matches(url: &str) -> bool {
    page(url).is_some()
}

fn thumbs(asset: &Value) -> Vec<Thumbnail> {
    let mut t: Vec<Thumbnail> = asset["imageAsset"]["Ratio16x9"]
        .as_array()
        .or_else(|| asset["Ratio16x9"].as_array())
        .into_iter()
        .flatten()
        .filter_map(|i| Some(Thumbnail { url: jstr(i, &["url"])?, width: jnum(i, &["width"]).map(|n| n as u32), height: jnum(i, &["height"]).map(|n| n as u32) }))
        .collect();
    t.sort_by_key(|x| x.width.unwrap_or(0));
    t
}

/// A clip as a video: `node` is a page's `video`, an article's `VideoElement`/`AudioElement`, or a legacy item.
fn clip_media(node: &Value, url: &str) -> Option<Media> {
    let asset = if node["videoAsset"].is_object() {
        &node["videoAsset"]
    } else if node["audioAsset"].is_object() {
        &node["audioAsset"]
    } else if node["asset"].is_object() {
        &node["asset"]
    } else {
        node
    };
    let id = jstr(asset, &["videoItem", "id"])
        .or_else(|| if std::ptr::eq(asset, node) || node["asset"].is_object() { None } else { jstr(asset, &["id"]) })
        .or_else(|| jstr(node, &["id"]))?;
    let mut formats = Vec::new();
    for f in asset["formats"].as_array().into_iter().flatten() {
        let Some(u) = jstr(f, &["url"]) else { continue };
        let mime = jstr(f, &["mimetype"]).unwrap_or_default();
        if mime.contains("mpegurl") {
            formats.push(Format::hls("hls", &u));
        } else if mime.contains("dash") {
            let mut d = Format::dash("dash", &u);
            d.preference = Some(-1);
            formats.push(d);
        } else if mime.starts_with("audio/") {
            formats.push(Format::http("mp3", &u, "mp3").audio_only("mp3"));
        } else if mime.starts_with("video/") {
            formats.push(Format::http("http", &u, "mp4"));
        }
    }
    // Legacy shapes: `source.url` (HLS) and `media.src` (MP3).
    if let Some(u) = jstr(node, &["source", "url"]) {
        formats.push(Format::hls("hls", &u));
    }
    if let Some(u) = jstr(node, &["media", "src"]) {
        formats.push(Format::http("mp3", &u, "mp3").audio_only("mp3"));
    }
    if formats.is_empty() {
        return None;
    }
    let thumbnails = thumbs(asset);
    let ts = jstr(node, &["createdAt"]).or_else(|| jstr(node, &["publishedAt"])).and_then(|d| unix_from_iso(&d));
    Some(Media {
        id: id.clone(),
        title: jstr(node, &["title"]).unwrap_or(id),
        extractor: "NOSNLArticle".into(),
        webpage_url: url.to_string(),
        description: jstr(node, &["description"]),
        duration: jnum(asset, &["durationInSeconds"]).or_else(|| jstr(node, &["duration"]).and_then(|d| parse_duration(&d))),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        tags: node["keywords"].as_array().into_iter().flatten().filter_map(|k| jstr(k, &["label"])).collect(),
        thumbnail: thumbnails.last().map(|t| t.url.clone()),
        thumbnails,
        formats,
        ..Default::default()
    })
}

/// Every clip element of an article (searched through nested content), in order.
fn article_clips<'a>(v: &'a Value, out: &mut Vec<&'a Value>) {
    match v {
        Value::Object(m) => {
            let t = m.get("__typename").and_then(Value::as_str).unwrap_or("");
            let legacy = m.get("type").and_then(Value::as_str).is_some_and(|t| t == "video" || t == "audio");
            if t == "VideoElement" || t == "AudioElement" || legacy {
                out.push(v);
                return;
            }
            m.values().for_each(|x| article_clips(x, out));
        }
        Value::Array(a) => a.iter().for_each(|x| article_clips(x, out)),
        _ => {}
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (is_video, id) = page(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (base, item) = split_item(url);
    let (_, html) = http.get_text(&base, &[]).await?;
    let nd = next_data(&html).ok_or_else(|| ExtractError::parse("NOS: no page data"))?;
    let props = &nd["props"]["pageProps"];
    if is_video {
        let v = if props["video"].is_object() { &props["video"] } else { &props["data"]["video"] };
        return clip_media(v, &base).map(Extracted::Video).ok_or_else(|| ExtractError::unavailable("NOS: no streams for this video"));
    }
    let article = if props["article"].is_object() { &props["article"] } else { &props["data"] };
    let mut clips = Vec::new();
    article_clips(if article["content"].is_null() { &article["items"] } else { &article["content"] }, &mut clips);
    let media: Vec<Media> = clips.iter().filter_map(|c| clip_media(c, &base)).collect();
    if let Some(item) = item {
        return media.into_iter().find(|m| m.id == item).map(Extracted::Video).ok_or_else(|| ExtractError::unavailable("NOS: no such clip on this page"));
    }
    if media.is_empty() {
        return Err(ExtractError::unavailable("NOS: no video or audio on this page"));
    }
    let entries = media
        .iter()
        .map(|m| Entry { url: item_link(&base, &m.id), id: Some(m.id.clone()), title: Some(m.title.clone()), duration: m.duration, ..Default::default() })
        .collect();
    Ok(Extracted::Playlist(Playlist {
        id: jstr(article, &["id"]).unwrap_or(id),
        title: jstr(article, &["title"]).or_else(|| meta(&html, &["og:title", "title"])).unwrap_or_default(),
        extractor: "NOSNLArticle".into(),
        webpage_url: base,
        entries,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_clips() {
        assert_eq!(page("https://nos.nl/video/2452718-xi-en-trudeau-botsen-voor-de-camera"), Some((true, "2452718".into())));
        assert_eq!(page("https://nos.nl/artikel/2440409-vannacht-sliepen-weer"), Some((false, "2440409".into())));
        assert_eq!(page("https://nos.nl/nieuwsuur/artikel/2440353-verzakking-door-droogte"), Some((false, "2440353".into())));
        assert!(page("https://nos.nl/").is_none());
        assert!(page("https://nos.nl/artikel/abc").is_none());
        let a = serde_json::json!({"content": [{"__typename": "TextElement"}, {"__typename": "LinkContainerElement", "children": [
            {"__typename": "VideoElement", "id": "55756460", "title": "T1", "videoAsset": {"id": "299052", "durationInSeconds": 32, "videoItem": {"id": "2440505"},
             "formats": [{"mimetype": "application/vnd.apple.mpegurl", "url": "https://resolver/x?profile=hls"}, {"mimetype": "application/dash+xml", "url": "https://resolver/x?profile=dash"}]}}]},
            {"__typename": "AudioElement", "id": "9", "title": "A", "audioAsset": {"id": "77", "formats": [{"mimetype": "audio/mpeg", "url": "https://x/a.mp3"}]}}]});
        let mut c = Vec::new();
        article_clips(&a["content"], &mut c);
        assert_eq!(c.len(), 2);
        let m = clip_media(c[0], "https://nos.nl/artikel/1-x").unwrap();
        assert_eq!((m.id.as_str(), m.title.as_str(), m.duration, m.formats.len()), ("2440505", "T1", Some(32.0), 2));
        let m = clip_media(c[1], "https://nos.nl/artikel/1-x").unwrap();
        assert_eq!((m.id.as_str(), m.formats[0].ext.as_str()), ("77", "mp3"));
    }
}
