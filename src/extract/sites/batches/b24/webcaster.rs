//! Webcaster (`bl.webcaster.pro/{quote,media}/start/free_<id>/...`, the player XML with HLS tracks, and
//! `bl.webcaster.pro/feed/start/free_<id>/...`, a feed that points at one of those). The links are signed and expire.

use crate::extract::util::{host, path_parts, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

#[derive(Debug, PartialEq)]
enum Kind {
    Video(String),
    Feed(String),
}

fn kind(url: &str) -> Option<Kind> {
    if host(url) != "bl.webcaster.pro" {
        return None;
    }
    let p = path_parts(url);
    match p.as_slice() {
        [k, s, id, ..] if s == "start" => {
            let id = id.strip_prefix("free_").filter(|i| !i.is_empty())?.to_string();
            match k.as_str() {
                "quote" | "media" => Some(Kind::Video(id)),
                "feed" => Some(Kind::Feed(id)),
                _ => None,
            }
        }
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn text_of(doc: &roxmltree::Document, name: &str) -> Option<String> {
    doc.descendants().find(|n| n.has_tag_name(name)).and_then(|n| n.text()).map(|t| t.trim().to_string()).filter(|t| !t.is_empty())
}

/// An error the player XML carries (`<warning><message>…</message></warning>`), such as an expired link.
fn warning(doc: &roxmltree::Document) -> Option<String> {
    doc.root_element().has_tag_name("warning").then(|| text_of(doc, "message").unwrap_or_else(|| "unknown error".into()))
}

fn parse_video(xml: &str, id: &str, url: &str) -> Result<Media> {
    let doc = roxmltree::Document::parse(xml).map_err(|e| ExtractError::parse(format!("Webcaster: bad XML ({e})")))?;
    if let Some(w) = warning(&doc) {
        return Err(ExtractError::unavailable(format!("Webcaster said: {w}")));
    }
    let title = text_of(&doc, "event_name").ok_or_else(|| ExtractError::parse("Webcaster: no event name"))?;
    let mut formats = Vec::new();
    for iphone in doc.descendants().filter(|n| n.has_tag_name("iphone")) {
        for (tag, fid, pref) in [("track", "hls", 1), ("track_noise", "hls-noise", 0)] {
            for t in iphone.children().filter(|n| n.has_tag_name(tag)) {
                let Some(u) = t.text().map(str::trim).filter(|u| u.starts_with("http")) else { continue };
                if url_ext(u).as_deref() != Some("m3u8") {
                    continue;
                }
                let mut f = Format::hls(&format!("{fid}-{}", formats.len()), u);
                f.format_note = t.attribute("title").map(str::to_string);
                f.preference = Some(pref);
                formats.push(f);
            }
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Webcaster: no playable tracks"));
    }
    Ok(Media {
        id: id.to_string(),
        title,
        extractor: "Webcaster".into(),
        webpage_url: url.to_string(),
        thumbnail: text_of(&doc, "image"),
        formats,
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let k = kind(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, xml) = http.get_text(url, &[]).await?;
    match k {
        Kind::Video(id) => Ok(Extracted::Video(parse_video(&xml, &id, url)?)),
        Kind::Feed(_) => {
            let doc = roxmltree::Document::parse(&xml).map_err(|e| ExtractError::parse(format!("Webcaster: bad XML ({e})")))?;
            if let Some(w) = warning(&doc) {
                return Err(ExtractError::unavailable(format!("Webcaster said: {w}")));
            }
            let v = text_of(&doc, "video_hd").or_else(|| text_of(&doc, "video")).ok_or_else(|| ExtractError::parse("Webcaster: feed without video"))?;
            Ok(Extracted::Url { url: v })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(
            kind("http://bl.webcaster.pro/quote/start/free_c8cefd240aa593681c8d068cff59f407_hd/q393859/eb173f99dd5f558674dae55f4ba6806d/1480289104?sr%3D105%26fa%3D1%26type_id%3D18"),
            Some(Kind::Video("c8cefd240aa593681c8d068cff59f407_hd".into()))
        );
        assert!(matches("http://bl.webcaster.pro/media/start/free_6246c7a4453ac4c42b4398f840d13100_hd/2_2991109016/e8d0d82587ef435480118f9f9c41db41/4635726126"));
        assert_eq!(
            kind("http://bl.webcaster.pro/feed/start/free_c8cefd240aa593681c8d068cff59f407_hd/q393859/eb173f99dd5f558674dae55f4ba6806d/1480289104"),
            Some(Kind::Feed("c8cefd240aa593681c8d068cff59f407_hd".into()))
        );
        assert_eq!(kind("http://bl.webcaster.pro/quote/start/paid_x"), None);
    }

    #[test]
    fn xml() {
        let x = r#"<?xml version="1.0"?><video><event_name>Match</event_name><image>https://i/x.jpg</image>
            <iphone><track title="HD">https://s/a.m3u8</track><track_noise title="noise">https://s/b.m3u8</track_noise></iphone></video>"#;
        let m = parse_video(x, "id", "https://u").unwrap();
        assert_eq!(m.title, "Match");
        assert_eq!(m.formats.len(), 2);
        assert_eq!(m.formats[1].preference, Some(0));
        let w = r#"<?xml version="1.0"?><warning type="info"><message><![CDATA[Устаревший URL.]]></message></warning>"#;
        assert!(parse_video(w, "id", "https://u").unwrap_err().message.contains("Устаревший"));
    }
}
