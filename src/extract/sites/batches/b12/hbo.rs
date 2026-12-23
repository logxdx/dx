//! HBO.com videos (`hbo.com/video/...`, `/embed/...`): the page's `data-state` names the video's XML, which lists HLS,
//! DASH and MP4 renditions, title cards and captions.

use crate::extract::util::{html_unescape, url_join};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle, Thumbnail};
use regex::Regex;
use std::collections::BTreeMap;
use std::sync::OnceLock;

fn re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^https?://(?:www\.)?hbo\.com/(?:video|embed)(?:/[^/]+)*/(?P<id>[^/?#]+)").unwrap())
}

pub fn matches(url: &str) -> bool {
    re().is_match(url)
}

/// (width, height) of HBO's rendition names.
fn size(tag: &str) -> Option<(u32, u32)> {
    Some(match tag {
        "pro7" | "1920" => (1280, 720),
        "pro6" | "640" => (768, 432),
        "pro5" | "highwifi" | "high3g" => (640, 360),
        "medwifi" | "med3g" => (400, 224),
        _ => return None,
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if !matches(url) {
        return Err(ExtractError::unsupported(url));
    }
    let (_, page) = http.get_text(url, &[]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("HBO: this video page is gone (HBO's clips moved to Max)"),
        _ => e,
    })?;
    static STATE: OnceLock<Regex> = OnceLock::new();
    let state = STATE.get_or_init(|| Regex::new(r#"data-state="(\{.+?\})""#).unwrap());
    let st: serde_json::Value = state
        .captures(&page)
        .and_then(|c| serde_json::from_str(&html_unescape(&c[1])).ok())
        .ok_or_else(|| ExtractError::unavailable("HBO: no video on this page"))?;
    let loc = crate::extract::util::jstr(&st, &["video", "locationUrl"]).ok_or_else(|| ExtractError::unavailable("HBO: no video on this page"))?;
    let (_, xml) = http.get_text(&url_join(url, &loc), &[]).await?;
    parse_xml(&xml, url).map(Extracted::Video)
}

fn parse_xml(xml: &str, url: &str) -> Result<Media> {
    let doc = roxmltree::Document::parse(xml).map_err(|e| ExtractError::parse(format!("HBO: bad video XML ({e})")))?;
    let root = doc.root_element();
    fn child<'a, 'i>(n: roxmltree::Node<'a, 'i>, name: &str) -> Option<roxmltree::Node<'a, 'i>> {
        n.children().find(|c| c.has_tag_name(name))
    }
    fn text(n: roxmltree::Node, name: &str) -> Option<String> {
        child(n, name).and_then(|c| c.text()).map(|t| t.trim().to_string()).filter(|t| !t.is_empty())
    }
    let id = text(root, "id").ok_or_else(|| ExtractError::parse("HBO: video XML without an id"))?;
    let mut title = text(root, "title").ok_or_else(|| ExtractError::parse("HBO: video XML without a title"))?;
    if let Some(series) = text(root, "program") {
        title = format!("{series} - {title}");
    }
    let mut formats = Vec::new();
    let sources = child(root, "videos").and_then(|v| child(v, "sources")).ok_or_else(|| ExtractError::unavailable("HBO: no renditions"))?;
    for s in sources.children().filter(|n| n.is_element()) {
        let tag = s.tag_name().name();
        if tag == "size" {
            let Some(path) = s.descendants().find(|d| d.has_tag_name("path")).and_then(|p| p.text()).map(str::trim).filter(|p| p.starts_with("http")) else { continue };
            let wh = s.attribute("width").and_then(size);
            let mut f = Format::http(&wh.map(|(_, h)| format!("http-{h}p")).unwrap_or_else(|| "http".into()), path, "mp4");
            f.width = wh.map(|w| w.0);
            f.height = wh.map(|w| w.1);
            formats.push(f);
            continue;
        }
        let Some(u) = s.text().map(str::trim).filter(|u| u.starts_with("http")) else { continue };
        match tag {
            "tarball" => formats.push(Format::hls("hls", &u.replace(".tar", "/base_index_w8.m3u8"))),
            "hls" => formats.push(Format::hls("hls", &u.replace(".tar", "/base_index.m3u8"))),
            "dash" => formats.push(Format::dash("dash", &u.replace(".tar", "/manifest.mpd"))),
            _ => {
                let mut f = Format::http(&format!("http-{tag}"), u, "mp4");
                if let Some((w, h)) = size(tag) {
                    f.width = Some(w);
                    f.height = Some(h);
                }
                formats.push(f);
            }
        }
    }
    let thumbnails: Vec<Thumbnail> = child(root, "titleCardSizes")
        .into_iter()
        .flat_map(|c| c.children().filter(|n| n.is_element()))
        .filter_map(|s| Some(Thumbnail { url: text(s, "path")?, width: s.attribute("width").and_then(|w| w.parse().ok()), height: None }))
        .collect();
    let mut subtitles = BTreeMap::new();
    if let Some(cc) = text(root, "captionUrl") {
        subtitles.insert("en".to_string(), vec![Subtitle { url: cc, ext: "ttml".into(), name: None }]);
    }
    Ok(Media {
        id,
        title,
        extractor: "hbo".into(),
        webpage_url: url.into(),
        thumbnail: thumbnails.iter().max_by_key(|t| t.width.unwrap_or(0)).map(|t| t.url.clone()),
        thumbnails,
        subtitles,
        formats,
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_xml() {
        assert!(matches("https://www.hbo.com/video/game-of-thrones/seasons/season-8/videos/trailer"));
        assert!(matches("https://www.hbo.com/embed/abc"));
        assert!(!matches("https://www.hbo.com/game-of-thrones"));
        let xml = r#"<video><id>22113301</id><title>Trailer</title><program>Game of Thrones</program>
            <videos><sources><size width="1920"><path>https://a/b_1920.mp4</path></size><hls>https://a/v.tar</hls><highwifi>https://a/c.mp4</highwifi></sources></videos>
            <titleCardSizes><size width="960"><path>https://a/t.jpg</path></size></titleCardSizes><captionUrl>https://a/c.xml</captionUrl></video>"#;
        let m = parse_xml(xml, "u").unwrap();
        assert_eq!((m.id.as_str(), m.title.as_str()), ("22113301", "Game of Thrones - Trailer"));
        assert_eq!(m.formats.len(), 3);
        assert_eq!(m.formats[0].height, Some(720));
        assert_eq!(m.formats[1].url, "https://a/v/base_index.m3u8");
        assert_eq!(m.formats[2].width, Some(640));
        assert_eq!(m.thumbnails.len(), 1);
        assert!(m.subtitles.contains_key("en"));
    }
}
