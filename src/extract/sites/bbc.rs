//! BBC News and Sport clips (`bbc.com/news/videos/<id>`, `bbc.co.uk/news/articles/<id>`, `bbc.com/sport/.../videos/...`
//! and other news pages with players). The page's Next.js data names each clip's version id; the BBC media selector
//! (the `pc` and `mobile-tablet-main` sets, as yt-dlp asks) gives its HLS ladder, MP4 files and TTML captions. iPlayer
//! programmes are not covered. A page with several clips is a playlist.

use crate::extract::util::{date_from_unix, host, jnum, jstr, json_after_re, meta, path_parts};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle, Thumbnail};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

pub fn matches(url: &str) -> bool {
    let p = path_parts(url);
    matches!(host(url).as_str(), "bbc.com" | "bbc.co.uk")
        && matches!(p.first().map(String::as_str), Some("news" | "sport"))
        && p.len() >= 2
}

/// Every `mediaMetadata` model (one per clip) in the page's Next.js data, in page order.
fn clip_models(next: &Value) -> Vec<Value> {
    fn walk(v: &Value, out: &mut Vec<Value>) {
        match v {
            Value::Object(m) => {
                if m.get("type").and_then(Value::as_str) == Some("mediaMetadata") {
                    if let Some(model) = m.get("model").filter(|x| x["versions"][0]["versionId"].is_string()) {
                        if !out.iter().any(|o| o["versions"][0]["versionId"] == model["versions"][0]["versionId"]) {
                            out.push(model.clone());
                        }
                        return;
                    }
                }
                m.values().for_each(|x| walk(x, out));
            }
            Value::Array(a) => a.iter().for_each(|x| walk(x, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(&next["props"]["pageProps"], &mut out);
    out
}

/// Formats and captions of the media selector answer `d`; `seen` keeps one connection per rendition.
fn from_selection(d: &Value, formats: &mut Vec<Format>, subs: &mut Vec<Subtitle>, seen: &mut Vec<String>) {
    for m in d["media"].as_array().into_iter().flatten() {
        let kind = jstr(m, &["kind"]).unwrap_or_default();
        let conns: Vec<&Value> = m["connection"].as_array().into_iter().flatten().collect();
        // The https connection of each transfer format, whichever CDN comes first.
        for tf in ["hls", "dash", "plain"] {
            let Some(c) = conns
                .iter()
                .find(|c| jstr(c, &["transferFormat"]).as_deref() == Some(tf) && jstr(c, &["protocol"]).as_deref() == Some("https"))
            else {
                continue;
            };
            let Some(href) = jstr(c, &["href"]) else { continue };
            let key = format!("{kind}/{tf}/{}/{}", jstr(m, &["bitrate"]).unwrap_or_default(), jstr(m, &["height"]).unwrap_or_default());
            if seen.contains(&key) {
                continue;
            }
            seen.push(key);
            match (kind.as_str(), tf) {
                ("captions", _) => subs.push(Subtitle { url: href, ext: "ttml".into(), name: None }),
                ("video" | "audio", "hls") => formats.push(Format::hls("hls", &href)),
                ("video" | "audio", "dash") => formats.push(Format::dash("dash", &href)),
                ("video", "plain") => {
                    let br = jnum(m, &["bitrate"]);
                    let mut f = Format::http(&format!("http-{}", br.unwrap_or(0.0) as u64), &href, "mp4");
                    f.width = jnum(m, &["width"]).map(|w| w as u32);
                    f.height = jnum(m, &["height"]).map(|h| h as u32);
                    f.tbr = br;
                    f.filesize = jnum(m, &["media_file_size"]).map(|s| s as u64);
                    formats.push(f);
                }
                ("audio", "plain") => {
                    let br = jnum(m, &["bitrate"]);
                    let mut f = Format::http(&format!("audio-{}", br.unwrap_or(0.0) as u64), &href, "m4a").audio_only("mp4a");
                    f.abr = br;
                    formats.push(f);
                }
                _ => {}
            }
        }
    }
}

async fn clip(http: &Http, model: &Value, page_url: &str) -> Result<Media> {
    let vid = jstr(model, &["versions", "0", "versionId"]).ok_or_else(|| ExtractError::parse("BBC: clip without a version id"))?;
    let mut formats = Vec::new();
    let mut subs = Vec::new();
    let mut seen = Vec::new();
    let mut refusal = None;
    for set in ["pc", "mobile-tablet-main"] {
        let api = format!("https://open.live.bbc.co.uk/mediaselector/6/select/version/2.0/mediaset/{set}/vpid/{vid}/format/json");
        let (_, d) = http.get_json_status(&api, &[]).await?;
        if let Some(r) = jstr(&d, &["result"]) {
            refusal = Some(r);
            continue;
        }
        from_selection(&d, &mut formats, &mut subs, &mut seen);
    }
    if formats.is_empty() {
        return Err(match refusal.as_deref() {
            Some("geolocation" | "notukerror") => ExtractError::new("GEO_BLOCKED", "BBC: this clip plays only in the UK (try --proxy)"),
            Some(r) => ExtractError::unavailable(format!("BBC: the media selector said {r}")),
            None => ExtractError::unavailable("BBC: no streams for this clip"),
        });
    }
    let thumb = jstr(model, &["imageUrl"]).map(|u| u.replace("$recipe", "raw").replace("$width", "1024"));
    let ts = jnum(model, &["versions", "0", "availableFrom"]).map(|ms| (ms / 1000.0) as i64);
    let description = ["long", "medium", "short"].iter().find_map(|k| jstr(model, &["synopses", k]));
    Ok(Media {
        id: vid.clone(),
        title: jstr(model, &["title"]).unwrap_or(vid.clone()),
        extractor: "bbc".into(),
        webpage_url: page_url.to_string(),
        description,
        duration: jnum(model, &["versions", "0", "duration"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), width: None, height: None }).collect(),
        thumbnail: thumb,
        formats,
        subtitles: if subs.is_empty() { Default::default() } else { [("en".to_string(), subs)].into_iter().collect() },
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (base, wanted) = match url.split_once("#bbc-vpid=") {
        Some((b, v)) => (b.to_string(), Some(v.to_string())),
        None => (url.to_string(), None),
    };
    let (page_url, html) = http.get_text(&base, &[]).await?;
    static NEXT: OnceLock<Regex> = OnceLock::new();
    let marker = NEXT.get_or_init(|| Regex::new(r#"<script[^>]+id="__NEXT_DATA__"[^>]*>"#).unwrap());
    let next = json_after_re(&html, marker).ok_or_else(|| ExtractError::unavailable("BBC: no clip data on this page"))?;
    let models = clip_models(&next);
    if let Some(v) = wanted {
        let m = models.iter().find(|m| m["versions"][0]["versionId"].as_str() == Some(&v)).ok_or_else(|| ExtractError::unavailable("BBC: that clip is no longer on the page"))?;
        return Ok(Extracted::Video(clip(http, m, &page_url).await?));
    }
    match models.len() {
        0 => Err(ExtractError::unavailable("BBC: no video on this page")),
        1 => Ok(Extracted::Video(clip(http, &models[0], &page_url).await?)),
        _ => Ok(Extracted::Playlist(Playlist {
            id: path_parts(&page_url).last().cloned().unwrap_or_else(|| "bbc".into()),
            title: meta(&html, &["og:title"]).unwrap_or_else(|| "BBC".into()),
            extractor: "bbc".into(),
            webpage_url: page_url.clone(),
            uploader: Some("BBC".into()),
            entries: models
                .iter()
                .filter_map(|m| {
                    let v = jstr(m, &["versions", "0", "versionId"])?;
                    Some(Entry {
                        url: format!("{page_url}#bbc-vpid={v}"),
                        id: Some(v),
                        title: jstr(m, &["title"]),
                        duration: jnum(m, &["versions", "0", "duration"]),
                        uploader: None,
                    })
                })
                .collect(),
        })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_models_and_selection() {
        assert!(matches("https://www.bbc.com/news/videos/cke898jj03g8o"));
        assert!(matches("https://www.bbc.co.uk/news/articles/c0abc"));
        assert!(!matches("https://www.bbc.co.uk/iplayer/episode/m001"));
        let next = serde_json::json!({"props": {"pageProps": {"page": {"x": {"contents": [{"type": "video", "model": {"blocks": [
            {"type": "media", "model": {"blocks": [{"type": "mediaMetadata", "model": {"title": "T", "versions": [{"versionId": "p0pv2swl", "duration": 119}]}}]}}]}}]}}}}});
        let m = clip_models(&next);
        assert_eq!(m.len(), 1);
        assert_eq!(m[0]["title"], "T");
        let sel = serde_json::json!({"media": [
            {"kind": "video", "bitrate": "800", "width": "640", "height": "360", "connection": [
                {"transferFormat": "plain", "protocol": "http", "href": "http://a/x.mp4"},
                {"transferFormat": "plain", "protocol": "https", "href": "https://a/x.mp4"},
                {"transferFormat": "plain", "protocol": "https", "href": "https://b/x.mp4"}]},
            {"kind": "captions", "connection": [{"transferFormat": "plain", "protocol": "https", "href": "https://a/c.xml"}]}]});
        let (mut f, mut s, mut seen) = (Vec::new(), Vec::new(), Vec::new());
        from_selection(&sel, &mut f, &mut s, &mut seen);
        assert_eq!((f.len(), f[0].url.as_str(), f[0].height), (1, "https://a/x.mp4", Some(360)));
        assert_eq!(s[0].ext, "ttml");
    }
}
