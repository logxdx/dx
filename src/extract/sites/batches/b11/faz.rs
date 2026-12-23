//! FAZ.NET (`faz.net/.../<slug>-<id>.html`). Older video pages carry the player's XML config in a
//! `data-videojs-media` attribute (MP4 files in three qualities); current pages embed their clips from YouTube
//! (handed to dx's YouTube extractor) or another player named in the page's JSON-LD.

use crate::extract::util::{host, html_unescape, json_ld, jstr, meta, parse_duration, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use regex::Regex;

pub fn matches(url: &str) -> bool {
    page_id(url).is_some()
}

fn page_id(url: &str) -> Option<String> {
    if host(url) != "faz.net" {
        return None;
    }
    let last = path_parts(url).pop()?;
    let stem = last.strip_suffix(".html")?;
    let (_, id) = stem.rsplit_once('-')?;
    (!id.is_empty() && id.chars().all(|c| c.is_ascii_digit())).then(|| id.to_string())
}

fn xml_text(node: roxmltree::Node, path: &[&str]) -> Option<String> {
    let mut n = node;
    for p in path {
        n = n.children().find(|c| c.has_tag_name(*p))?;
    }
    n.text().map(|t| t.trim().to_string()).filter(|t| !t.is_empty())
}

/// Formats, thumbnail and duration from the legacy player XML.
fn legacy_config(xml: &str) -> Option<(Vec<Format>, Option<String>, Option<f64>)> {
    let doc = roxmltree::Document::parse(xml).ok()?;
    let root = doc.root_element();
    let enc = root.descendants().find(|n| n.has_tag_name("ENCODINGS"))?;
    let dims = Regex::new(r"(\d+)x(\d+)_(\d+)\.mp4").unwrap();
    let mut formats = Vec::new();
    for (pref, code) in ["LOW", "HIGH", "HQ"].iter().enumerate() {
        let Some(e) = enc.children().find(|c| c.has_tag_name(*code)) else { continue };
        let Some(u) = xml_text(e, &["FILENAME"]) else { continue };
        let mut f = Format::http(&code.to_ascii_lowercase(), &u, "mp4");
        f.tbr = xml_text(e, &["AVERAGEBITRATE"]).and_then(|t| t.replace(',', ".").parse::<f64>().ok()).map(|b| (b / 1000.0).floor());
        f.vcodec = xml_text(e, &["CODEC"]);
        if let Some(c) = dims.captures(&u) {
            f.width = c[1].parse().ok();
            f.height = c[2].parse().ok();
            f.tbr = f.tbr.or_else(|| c[3].parse().ok());
        }
        f.preference = Some(pref as i32);
        formats.push(f);
    }
    let thumb = root.descendants().find(|n| n.has_tag_name("STILL")).and_then(|s| xml_text(s, &["STILL_BIG"]));
    let duration = xml_text(root, &["DURATION"]).and_then(|d| d.parse().ok());
    Some((formats, thumb, duration))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = page_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    // FAZ's bot check (Centinel) answers a 302 without a Location, with a challenge script; dx doesn't solve it.
    let (_, html) = http.get_text(url, &[]).await.map_err(|e| if e.message.contains(" 302 ") { ExtractError::blocked("faz.net") } else { e })?;
    if html.contains("centinelanalytica.com/script.js") {
        return Err(ExtractError::blocked("faz.net"));
    }
    let title = meta(&html, &["og:title", "twitter:title"]).map(|t| html_unescape(t.trim()));
    let description = meta(&html, &["og:description", "description"]).map(|d| d.trim().to_string());
    if let Some(cfg) = Regex::new(r"data-videojs-media='([^']+)").unwrap().captures(&html) {
        let media = html_unescape(&cfg[1]);
        if media == "extern" {
            if let Some(c) = Regex::new(r"<iframe[^>]+?src='((?:https?:)?//player\.performgroup\.com/eplayer/eplayer\.html#/?[0-9a-f]{26}\.[0-9a-z]{26})")
                .unwrap()
                .captures(&html)
            {
                return Ok(Extracted::Url { url: crate::extract::util::abs_url(&c[1]) });
            }
        } else if let Some((formats, thumbnail, duration)) = legacy_config(&media) {
            if !formats.is_empty() {
                return Ok(Extracted::Video(Media {
                    id,
                    title: title.unwrap_or_default(),
                    extractor: "faz.net".into(),
                    webpage_url: url.to_string(),
                    description,
                    thumbnail,
                    duration,
                    formats,
                    ..Default::default()
                }));
            }
        }
    }
    // Current pages: the clip's JSON-LD names its embed (YouTube, mostly) or a file.
    for v in json_ld(&html) {
        if v["@type"].as_str() != Some("VideoObject") {
            continue;
        }
        if let Some(u) = jstr(&v, &["contentUrl"]).filter(|u| u.starts_with("http")) {
            let ext = crate::extract::util::url_ext(&u).unwrap_or_else(|| "mp4".into());
            let f = if ext == "m3u8" { Format::hls("hls", &u) } else { Format::http("http", &u, &ext) };
            return Ok(Extracted::Video(Media {
                id,
                title: jstr(&v, &["name"]).or(title).unwrap_or_default(),
                extractor: "faz.net".into(),
                webpage_url: url.to_string(),
                description: jstr(&v, &["description"]).or(description),
                thumbnail: jstr(&v, &["thumbnailUrl", "0"]).or_else(|| jstr(&v, &["thumbnailUrl"])),
                duration: jstr(&v, &["duration"]).and_then(|d| parse_duration(&d)),
                formats: vec![f],
                ..Default::default()
            }));
        }
        if let Some(u) = jstr(&v, &["embedUrl"]).filter(|u| u.starts_with("http")) {
            return Ok(Extracted::Url { url: u });
        }
    }
    if let Some(c) = Regex::new(r#"(?:youtube(?:-nocookie)?\.com/embed/|"embedType":\s*"youtube"[^}]*?"embedId":\s*")([\w-]{11})"#).unwrap().captures(&html) {
        return Ok(Extracted::Url { url: format!("https://www.youtube.com/watch?v={}", &c[1]) });
    }
    Err(ExtractError::unavailable("FAZ.NET: no video on this page"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_legacy_xml() {
        assert_eq!(
            page_id("http://www.faz.net/multimedia/videos/stockholm-chemie-nobelpreis-fuer-drei-amerikanische-forscher-12610585.html").as_deref(),
            Some("12610585")
        );
        assert_eq!(page_id("http://www.faz.net/-13659345.html").as_deref(), Some("13659345"));
        assert_eq!(page_id("http://www.faz.net/aktuell/politik/-13659345.html").as_deref(), Some("13659345"));
        assert_eq!(page_id("https://www.faz.net/video/mit-der-d-mark-auf-den-weihnachtsmarkt-201799298.html").as_deref(), Some("201799298"));
        assert!(page_id("https://www.faz.net/aktuell/").is_none());
        assert!(page_id("https://www.faz.net/aktuell/x-12a.html").is_none());
        let xml = "<VIDEO><DURATION>94</DURATION><STILL><STILL_BIG>https://x/s.jpg</STILL_BIG></STILL><ENCODINGS>\
            <LOW><FILENAME>https://x/v_480x270_500.mp4</FILENAME><AVERAGEBITRATE>512000,5</AVERAGEBITRATE><CODEC>H264</CODEC></LOW>\
            <HQ><FILENAME>https://x/v_1280x720_2000.mp4</FILENAME></HQ></ENCODINGS></VIDEO>";
        let (f, thumb, dur) = legacy_config(xml).unwrap();
        assert_eq!(f.len(), 2);
        assert_eq!((f[0].format_id.as_str(), f[0].width, f[0].tbr), ("low", Some(480), Some(512.0)));
        assert_eq!((f[1].format_id.as_str(), f[1].height, f[1].tbr, f[1].preference), ("hq", Some(720), Some(2000.0), Some(2)));
        assert_eq!((thumb.as_deref(), dur), (Some("https://x/s.jpg"), Some(94.0)));
    }
}
