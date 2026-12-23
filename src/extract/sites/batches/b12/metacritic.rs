//! Metacritic trailers (`metacritic.com/.../trailers/<id>`): the clip's MP4 renditions from the site's `video_data`
//! XML. Metacritic stopped hosting trailers, so most links now answer "not found".

use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use regex::Regex;
use std::sync::OnceLock;

fn re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^https?://(?:www\.)?metacritic\.com/.+?/trailers/(?P<id>\d+)").unwrap())
}

pub fn matches(url: &str) -> bool {
    re().is_match(url)
}

/// The XML with its stray `&`s escaped (yt-dlp's `fix_xml_ampersands`).
fn fix_ampersands(xml: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    let r = RE.get_or_init(|| Regex::new(r"&(?:(amp|lt|gt|apos|quot|#x[0-9a-fA-F]{0,4}|#[0-9]{0,4});)?").unwrap());
    r.replace_all(xml, |c: &regex::Captures| if c.get(1).is_some() { c[0].to_string() } else { "&amp;".to_string() }).into_owned()
}

fn parse(xml: &str, id: &str, url: &str) -> Result<Media> {
    let fixed = fix_ampersands(xml);
    let doc = roxmltree::Document::parse(&fixed).map_err(|e| ExtractError::parse(format!("Metacritic: bad video XML ({e})")))?;
    let text = |n: roxmltree::Node, name: &str| n.children().find(|c| c.has_tag_name(name)).and_then(|c| c.text()).map(|t| t.trim().to_string());
    let clip = doc
        .descendants()
        .filter(|n| n.has_tag_name("clip"))
        .find(|c| text(*c, "id").as_deref() == Some(id))
        .ok_or_else(|| ExtractError::unavailable("Metacritic: trailer not found"))?;
    let mut formats = Vec::new();
    for vf in clip.descendants().filter(|n| n.has_tag_name("videoFile")) {
        let (Some(rate), Some(path)) = (text(vf, "rate"), text(vf, "filePath")) else { continue };
        let mut f = Format::http(&rate, &path, "mp4");
        f.tbr = rate.parse().ok();
        formats.push(f);
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Metacritic: no renditions"));
    }
    Ok(Media {
        id: id.to_string(),
        title: text(clip, "title").unwrap_or_else(|| id.to_string()),
        extractor: "Metacritic".into(),
        webpage_url: url.into(),
        duration: text(clip, "duration").and_then(|d| d.parse().ok()),
        formats,
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = re().captures(url).map(|c| c["id"].to_string()).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, xml) = http.get_text(&format!("https://www.metacritic.com/video_data?video={id}"), &[]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("Metacritic: trailer not found (Metacritic no longer hosts trailers)"),
        _ => e,
    })?;
    let mut m = parse(&xml, &id, url)?;
    if let Ok((_, page)) = http.get_text(url, &[]).await {
        static DESC: OnceLock<Regex> = OnceLock::new();
        let r = DESC.get_or_init(|| Regex::new(r"(?s)<b>Description:</b>(.*?)</p>").unwrap());
        m.description = r.captures(&page).map(|c| crate::extract::sites::feed::clean_html(&c[1])).filter(|d| !d.is_empty());
    }
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_xml() {
        assert!(matches("http://www.metacritic.com/game/playstation-4/tales-from-the-borderlands-a-telltale-game-series/trailers/5740315"));
        assert!(!matches("https://www.metacritic.com/game/x/"));
        let xml = "<videoData><playList><clip><id>1</id><title>A</title></clip><clip><id>5740315</id><title>Tales &amp; Finale & more</title>\
            <httpURI><videoFile><rate>1500</rate><filePath>https://a/b.mp4?x=1&y=2</filePath></videoFile></httpURI></clip></playList></videoData>";
        let m = parse(xml, "5740315", "u").unwrap();
        assert_eq!(m.title, "Tales & Finale & more");
        assert_eq!(m.formats[0].url, "https://a/b.mp4?x=1&y=2");
        assert_eq!(m.formats[0].tbr, Some(1500.0));
    }
}
