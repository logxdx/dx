//! uStudio: a video page (`ustudio.com/video/<id>/<slug>`, its player's `config.xml` qualities with the page's
//! metadata) and the embed player (`app.ustudio.com/embed/<uploader>/<id>`, its `config.json` transcodes), as yt-dlp
//! reads them. (Both answered 404 or nothing when this was ported.)

use super::common::cap;
use crate::extract::util::{html_unescape, jnum, jstr, meta};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};
use serde_json::Value;

#[derive(Debug, PartialEq)]
enum Kind {
    /// (id, display id).
    Video(String, String),
    /// (uploader id, id).
    Embed(String, String),
}

fn kind(url: &str) -> Option<Kind> {
    if let Some(c) = crate::extract::util::regex_cached(r"^https?://(?:(?:www|v1)\.)?ustudio\.com/video/([^/]+)/([^/?#&]+)").ok()?.captures(url) {
        return Some(Kind::Video(c[1].to_string(), c[2].to_string()));
    }
    let c = crate::extract::util::regex_cached(r"^https?://(?:(?:app|embed)\.)?ustudio\.com/embed/([^/]+)/([^/?#&]+)").ok()?.captures(url)?;
    Some(Kind::Embed(c[1].to_string(), c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// The `<qualities><quality><{kind} url=.. width=.. height=../>` entries of a player config.
fn config_items(xml: &str, kind: &str) -> Vec<(String, Option<u32>, Option<u32>)> {
    let Ok(doc) = roxmltree::Document::parse(xml) else { return Vec::new() };
    doc.descendants()
        .filter(|n| n.has_tag_name(kind) && n.parent().is_some_and(|p| p.has_tag_name("quality")))
        .filter_map(|n| Some((html_unescape(n.attribute("url")?), n.attribute("width").and_then(|w| w.parse().ok()), n.attribute("height").and_then(|h| h.parse().ok()))))
        .collect()
}

fn embed_formats(v: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    for (ext, qs) in v["transcodes"].as_object().into_iter().flatten() {
        for q in qs.as_array().into_iter().flatten() {
            let Some(u) = jstr(q, &["url"]) else { continue };
            let h = jnum(q, &["height"]).map(|x| x as u32);
            let id = h.map(|h| format!("{ext}-{h}p")).unwrap_or_else(|| ext.clone());
            let mut f = Format::http(&id, &u, if ext == "hls" { "mp4" } else { ext.as_str() });
            if u.contains(".m3u8") {
                f = Format::hls(&id, &u);
            }
            f.height = h;
            f.width = jnum(q, &["width"]).map(|x| x as u32);
            out.push(f);
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Video(id, display) => {
            let (_, xml) = http.get_text(&format!("http://v1.ustudio.com/embed/{id}/ustudio/config.xml"), &[]).await?;
            let formats: Vec<Format> = config_items(&xml, "video")
                .into_iter()
                .map(|(u, w, h)| {
                    let mut f = Format::http(&format!("{}p", h.unwrap_or(0)), &u, "mp4");
                    f.width = w;
                    f.height = h;
                    f
                })
                .collect();
            let (_, page) = http.get_text(url, &[]).await?;
            let thumbs: Vec<Thumbnail> = config_items(&xml, "image").into_iter().map(|(url, width, height)| Thumbnail { url, width, height }).collect();
            let date = cap(r"(?s)Uploaded by\s*.+?\s*on\s*<span>([^<]+)</span>", &page, "");
            Ok(Extracted::Video(Media {
                id,
                title: meta(&page, &["og:title"]).unwrap_or(display),
                extractor: "ustudio".into(),
                webpage_url: url.to_string(),
                description: meta(&page, &["og:description"]),
                uploader: cap(r"Uploaded by\s*<a[^>]*>([^<]+)<", &page, ""),
                upload_date: date.and_then(|d| parse_us_date(&d)),
                thumbnail: thumbs.last().map(|t| t.url.clone()),
                thumbnails: thumbs,
                formats,
                ..Default::default()
            }))
        }
        Kind::Embed(uploader, id) => {
            let d = http.get_json(&format!("http://app.ustudio.com/embed/{uploader}/{id}/config.json"), &[]).await?;
            let v = d["videos"].get(0).ok_or_else(|| ExtractError::unavailable("uStudio: no video in this player"))?;
            let thumbs: Vec<Thumbnail> = v["images"].as_array().into_iter().flatten().filter_map(|i| Some(Thumbnail { url: jstr(i, &["url"])?, width: None, height: None })).collect();
            Ok(Extracted::Video(Media {
                id: id.clone(),
                title: jstr(v, &["name"]).unwrap_or(id),
                extractor: "ustudio:embed".into(),
                webpage_url: url.to_string(),
                description: jstr(v, &["description"]),
                duration: jnum(v, &["duration"]),
                uploader_id: Some(uploader),
                tags: v["keywords"].as_array().map(|a| a.iter().filter_map(|t| t.as_str().map(str::to_string)).collect()).unwrap_or_default(),
                thumbnail: thumbs.first().map(|t| t.url.clone()),
                thumbnails: thumbs,
                formats: embed_formats(v),
                ..Default::default()
            }))
        }
    }
}

/// `YYYYMMDD` from "November 7, 2011" or "Nov 7, 2011".
fn parse_us_date(s: &str) -> Option<String> {
    let c = crate::extract::util::regex_cached(r"([A-Za-z]{3})[a-z]*\.?\s+(\d{1,2}),?\s+(\d{4})").ok()?.captures(s.trim())?;
    let m = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"].iter().position(|m| c[1].eq_ignore_ascii_case(m))? + 1;
    Some(format!("{}{m:02}{:02}", &c[3], c[2].parse::<u32>().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls() {
        assert_eq!(kind("http://ustudio.com/video/Uxu2my9bgSph/san_francisco_golden_gate_bridge"), Some(Kind::Video("Uxu2my9bgSph".into(), "san_francisco_golden_gate_bridge".into())));
        assert_eq!(kind("http://app.ustudio.com/embed/DeN7VdYRDKhP/Uw7G1kMCe65T"), Some(Kind::Embed("DeN7VdYRDKhP".into(), "Uw7G1kMCe65T".into())));
        assert!(!matches("http://ustudio.com/about"));
    }

    #[test]
    fn configs() {
        let xml = r#"<config><qualities><quality><video url="http://a/v.mp4?x=1&amp;y=2" width="640" height="360"/><image url="http://a/i.jpg"/></quality></qualities></config>"#;
        let v = config_items(xml, "video");
        assert_eq!(v, vec![("http://a/v.mp4?x=1&y=2".to_string(), Some(640), Some(360))]);
        assert_eq!(config_items(xml, "image").len(), 1);
        let f = embed_formats(&json!({"transcodes": {"mp4": [{"url": "http://a/b.mp4", "height": 720, "width": 1280}, {"url": null}]}}));
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].format_id, "mp4-720p");
        assert_eq!(parse_us_date("November 7, 2011").as_deref(), Some("20111107"));
    }
}
