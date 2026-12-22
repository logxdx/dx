//! Akamai's Adaptive Media Player feed (an MRSS document written as JSON, sometimes wrapped in a JSONP callback), the
//! video API ABC News and Fox News answer with. Not a site of its own: `abcnews` and `foxnews` call [`media_from`].

use crate::extract::sites::feed::unix_from_rfc2822;
use crate::extract::util::{date_from_unix, jnum, jstr, unix_from_iso, url_ext};
use crate::extract::{ExtractError, Format, Media, Result, Subtitle, Thumbnail};
use serde_json::Value;
use std::collections::BTreeMap;

/// The JSON inside a JSONP answer (`cb({...})`), or the answer itself.
pub fn strip_jsonp(text: &str) -> Option<Value> {
    let t = text.trim();
    if let Ok(v) = serde_json::from_str(t) {
        return Some(v);
    }
    let (a, b) = (t.find('{')?, t.rfind('}')?);
    serde_json::from_str(t.get(a..=b)?).ok()
}

/// A node the feed writes as one object or a list of them.
fn nodes(v: Option<&Value>) -> Vec<&Value> {
    match v {
        Some(Value::Array(a)) => a.iter().collect(),
        Some(o @ Value::Object(_)) => vec![o],
        _ => Vec::new(),
    }
}

/// `media-<name>` from the item's `media-group` or the item itself.
fn media_node<'a>(item: &'a Value, name: &str) -> Option<&'a Value> {
    let key = format!("media-{name}");
    item.get("media-group").and_then(|g| g.get(&key)).or_else(|| item.get(&key))
}

fn formats_from(item: &Value) -> Vec<Format> {
    let mut out: Vec<Format> = Vec::new();
    for c in nodes(media_node(item, "content")) {
        let a = &c["@attributes"];
        let Some(u) = jstr(a, &["url"]).filter(|u| u.starts_with("http")) else { continue };
        if out.iter().any(|f| f.url == u) {
            continue;
        }
        let t = jstr(a, &["type"]).unwrap_or_default().to_ascii_lowercase();
        let ext = url_ext(&u).unwrap_or_default();
        if t.contains("f4m") || ext == "f4m" {
            continue; // Adobe HDS: Flash only.
        }
        if t.contains("mpegurl") || ext == "m3u8" {
            out.push(Format::hls("hls", &u));
            continue;
        }
        let label = jstr(c, &["media-category", "@attributes", "label"]).unwrap_or_else(|| ext.clone());
        let mut f = Format::http(&label.to_ascii_lowercase().replace(' ', "_"), &u, if ext.is_empty() { "mp4" } else { &ext });
        f.tbr = jnum(a, &["bitrate"]).filter(|b| *b > 0.0);
        f.filesize = jnum(a, &["fileSize"]).map(|x| x as u64).filter(|x| *x > 0);
        f.width = jnum(a, &["width"]).map(|x| x as u32);
        f.height = jnum(a, &["height"]).map(|x| x as u32);
        if t.starts_with("audio/") {
            f = f.audio_only("mp4a.40.2");
        }
        out.push(f);
    }
    out
}

fn subtitles_from(item: &Value) -> BTreeMap<String, Vec<Subtitle>> {
    let mut subs: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for s in nodes(media_node(item, "subTitle")) {
        let a = &s["@attributes"];
        let Some(href) = jstr(a, &["href"]).filter(|u| u.starts_with("http")) else { continue };
        let t = jstr(a, &["type"]).unwrap_or_default();
        let ext = if t.contains("vtt") {
            "vtt".to_string()
        } else if t.contains("ttml") || t.contains("dfxp") {
            "ttml".to_string()
        } else if t.contains("srt") || t.contains("subrip") {
            "srt".to_string()
        } else {
            url_ext(&href).unwrap_or_else(|| "vtt".into())
        };
        let lang = jstr(a, &["lang"]).unwrap_or_else(|| "en".into());
        subs.entry(lang).or_default().push(Subtitle { url: href, ext, name: None });
    }
    subs
}

/// The video an AMP feed describes. `id` is used when the feed has no `guid`.
pub fn media_from(feed: &Value, id: &str, extractor: &str, webpage_url: &str) -> Result<Media> {
    let item = feed.pointer("/channel/item").filter(|i| i.is_object()).ok_or_else(|| {
        let why = jstr(feed, &["error"]).or_else(|| jstr(feed, &["message"])).unwrap_or_else(|| "no such video".into());
        ExtractError::unavailable(format!("{extractor}: {why}"))
    })?;
    let formats = formats_from(item);
    if formats.is_empty() {
        return Err(ExtractError::unavailable(format!("{extractor}: the feed lists no playable stream")));
    }
    let thumbnails: Vec<Thumbnail> = nodes(media_node(item, "thumbnail"))
        .into_iter()
        .filter_map(|t| {
            let a = &t["@attributes"];
            Some(Thumbnail { url: jstr(a, &["url"])?, width: jnum(a, &["width"]).map(|x| x as u32), height: jnum(a, &["height"]).map(|x| x as u32) })
        })
        .collect();
    let ts = ["timestamp", "pubDate"]
        .iter()
        .find_map(|k| jstr(item, &[k]).and_then(|s| unix_from_rfc2822(&s)))
        .or_else(|| jstr(item, &["dc-date"]).and_then(|s| unix_from_iso(&s)));
    let duration = nodes(media_node(item, "content")).first().and_then(|c| jnum(c, &["@attributes", "duration"]));
    let title = jstr(item, &["media-group", "media-title"]).or_else(|| jstr(item, &["title"])).unwrap_or_else(|| id.to_string());
    let description = jstr(item, &["media-group", "media-description"]).or_else(|| jstr(item, &["description"]));
    Ok(Media {
        id: jstr(item, &["guid"]).unwrap_or_else(|| id.to_string()),
        title,
        extractor: extractor.into(),
        webpage_url: webpage_url.into(),
        description: description.filter(|d| !d.trim().is_empty()),
        duration: duration.filter(|d| *d > 0.0),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnail: thumbnails.first().map(|t| t.url.clone()),
        thumbnails,
        is_live: item.get("isLiveVideo").and_then(Value::as_bool).filter(|l| *l),
        formats,
        subtitles: subtitles_from(item),
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_jsonp_feed() {
        let text = r#"uid_1({"channel":{"item":{"title":"T","guid":"6320653836112","pubDate":"Fri, 17 Feb 2023 05:22:24 GMT",
            "media-group":{"media-subTitle":{"@attributes":{"type":"text/vtt","lang":"en-us","href":"https://x/t.vtt"}},
            "media-content":[{"@attributes":{"url":"https://x/m.f4m","type":"video/f4m","duration":"404"}},
              {"@attributes":{"url":"https://x/master.m3u8","type":"application/x-mpegURL","duration":"404"}},
              {"@attributes":{"url":"https://x/a_700.mp4","type":"video/mp4"},"media-category":{"@attributes":{"label":"PDL_MED"}}},
              {"@attributes":{"url":"https://x/a_700.mp4","type":"video/mp4"},"media-category":{"@attributes":{"label":"PDL_LOW"}}}],
            "media-thumbnail":{"@attributes":{"url":"https://x/t.jpg","width":"640","height":"360"}}}}}})"#;
        let feed = strip_jsonp(text).unwrap();
        let m = media_from(&feed, "x", "foxnews", "https://www.foxnews.com/video/6320653836112").unwrap();
        assert_eq!(m.id, "6320653836112");
        assert_eq!(m.duration, Some(404.0));
        assert_eq!(m.upload_date.as_deref(), Some("20230217"));
        assert_eq!(m.formats.iter().map(|f| f.format_id.as_str()).collect::<Vec<_>>(), vec!["hls", "pdl_med"]);
        assert_eq!(m.subtitles["en-us"][0].ext, "vtt");
        assert_eq!(m.thumbnails[0].width, Some(640));
        assert!(media_from(&serde_json::json!({"error": "gone"}), "x", "abcnews", "u").is_err());
    }
}
