//! Golem.de videos (`video.golem.de/<rubrik>/<id>/<slug>.html`) through the player's XML (`/xml/<id>.xml`): one MP4
//! per quality (high, medium, ...) and the teaser images.

use super::common::{attrs, get_bytes, latin1, re};
use crate::extract::util::{html_unescape, url_ext, url_join};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};
use std::sync::OnceLock;

const PREFIX: &str = "https://video.golem.de/";

fn video_id(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"))?.strip_prefix("video.golem.de/")?;
    let mut parts = rest.split('/');
    let first = parts.next()?;
    let id = parts.next()?;
    // yt-dlp: `video\.golem\.de/.+?/(?P<id>.+?)/`: two segments, each followed by a slash.
    (!first.is_empty() && !id.is_empty() && rest.len() > first.len() + id.len() + 1 && !id.contains(['?', '#'])).then(|| id.to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// The top-level elements inside the root of `xml`: (name, start tag, inner text).
fn elements(xml: &str) -> Vec<(String, String, String)> {
    static OPEN: OnceLock<regex::Regex> = OnceLock::new();
    let open = re(&OPEN, r"<([A-Za-z][\w-]*)([^>]*)>");
    let body = match (xml.find("<file"), xml.rfind("</file>")) {
        (Some(s), Some(e)) => match xml[s..].find('>') {
            Some(gt) if s + gt + 1 <= e => &xml[s + gt + 1..e],
            _ => return Vec::new(),
        },
        _ => return Vec::new(),
    };
    let mut out = Vec::new();
    let mut pos = 0;
    while let Some(c) = open.captures_at(body, pos) {
        let m = c.get(0).unwrap();
        let name = c[1].to_string();
        if c[2].trim_end().ends_with('/') {
            out.push((name, m.as_str().to_string(), String::new()));
            pos = m.end();
            continue;
        }
        let close = format!("</{name}>");
        let Some(end) = body[m.end()..].find(&close) else { break };
        out.push((name, m.as_str().to_string(), body[m.end()..m.end() + end].to_string()));
        pos = m.end() + end + close.len();
    }
    out
}

/// The text of the first `<tag>` in `xml`.
fn text(xml: &str, tag: &str) -> Option<String> {
    let start = xml.find(&format!("<{tag}"))?;
    let gt = xml[start..].find('>')? + start + 1;
    let end = xml[gt..].find(&format!("</{tag}>"))? + gt;
    let t = html_unescape(xml[gt..end].trim());
    (!t.is_empty()).then_some(t)
}

fn without_teasers(xml: &str) -> String {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"(?s)<teaser[^>]*>.*?</teaser>").replace_all(xml, "").into_owned()
}

fn parse(xml: &str, id: &str) -> Media {
    let num = |a: &std::collections::BTreeMap<String, String>, k: &str| a.get(k).and_then(|v| v.parse::<u32>().ok()).filter(|n| *n > 0);
    let mut formats = Vec::new();
    let mut thumbnails = Vec::new();
    let mut title = None;
    let mut duration = None;
    for (name, tag, inner) in elements(xml) {
        match name.as_str() {
            "title" => title = Some(html_unescape(inner.trim())),
            "playtime" => duration = inner.trim().parse::<f64>().ok(),
            _ => {}
        }
        let own = without_teasers(&inner);
        let Some(u) = text(&own, "url") else { continue };
        let a = attrs(&tag);
        let filename = text(&own, "filename");
        let ext = filename.as_deref().and_then(|f| url_ext(&format!("x:/{f}"))).unwrap_or_else(|| "mp4".into());
        let mut f = Format::http(&name, &url_join(PREFIX, &u), &ext);
        f.width = num(&a, "width");
        f.height = num(&a, "height");
        f.filesize = text(&own, "filesize").and_then(|s| s.parse().ok());
        formats.push(f);
    }
    static TEASER: OnceLock<regex::Regex> = OnceLock::new();
    for c in re(&TEASER, r"(?s)(<teaser[^>]*>)(.*?)</teaser>").captures_iter(xml) {
        let Some(u) = text(&c[2], "url") else { continue };
        let a = attrs(&c[1]);
        thumbnails.push(Thumbnail { url: url_join(PREFIX, &u), width: num(&a, "width"), height: num(&a, "height") });
    }
    Media {
        id: id.to_string(),
        title: title.filter(|t| !t.is_empty()).unwrap_or_else(|| "golem".into()),
        extractor: "Golem".into(),
        duration,
        thumbnail: thumbnails.first().map(|t: &Thumbnail| t.url.clone()),
        thumbnails,
        formats,
        ..Default::default()
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let bytes = get_bytes(http, &format!("https://video.golem.de/xml/{id}.xml")).await.map_err(|e| {
        if e.code == "NOT_FOUND" {
            ExtractError::unavailable("Golem: video not found")
        } else {
            e
        }
    })?;
    let xml = match String::from_utf8(bytes) {
        Ok(s) if !s.contains("iso-8859-1") => s,
        Ok(s) => latin1(s.as_bytes()),
        Err(e) => latin1(e.as_bytes()),
    };
    let mut m = parse(&xml, &id);
    if m.formats.is_empty() {
        return Err(ExtractError::unavailable("Golem: no video files"));
    }
    m.webpage_url = url.to_string();
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    const XML: &str = r#"<?xml version="1.0" encoding="iso-8859-1"?>
<file>
    <id>14095</id>
    <title>iPhone 6 und 6 Plus - Test</title>
    <playtime unit="seconds">300.44</playtime>
    <high width="1280" height="720">
        <filename>iphone-6-und-6-plus-test-hd.mp4</filename>
        <filesize unit="bytes">65309548</filesize>
        <url>/download/14095?q=high</url>
        <teaser width="1920" height="1080"><url>/teaser/1/1/14095/review-snap.jpg</url></teaser>
    </high>
    <medium width="640" height="360">
        <filename>iphone-6-und-6-plus-test-sd.mp4</filename>
        <url>/download/14095?q=medium</url>
        <teaser width="0" height="0"><url></url></teaser>
    </medium>
<embedcode><![CDATA[<object width="480"></object>]]></embedcode>
    <relatedvideos><relatedvideo><id>14084</id></relatedvideo></relatedvideos>
</file>"#;

    #[test]
    fn links_and_xml() {
        assert_eq!(video_id("http://video.golem.de/handy/14095/iphone-6-und-6-plus-test.html").as_deref(), Some("14095"));
        assert!(!matches("https://video.golem.de/handy/14095"));
        assert!(!matches("https://www.golem.de/news/x-14095.html"));
        let m = parse(XML, "14095");
        assert_eq!(m.title, "iPhone 6 und 6 Plus - Test");
        assert_eq!(m.duration, Some(300.44));
        assert_eq!(m.formats.len(), 2);
        assert_eq!(m.formats[0].format_id, "high");
        assert_eq!(m.formats[0].url, "https://video.golem.de/download/14095?q=high");
        assert_eq!(m.formats[0].height, Some(720));
        assert_eq!(m.formats[0].filesize, Some(65309548));
        assert_eq!(m.thumbnails.len(), 1);
        assert_eq!(m.thumbnails[0].width, Some(1920));
    }
}
