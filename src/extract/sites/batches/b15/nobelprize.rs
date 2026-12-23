//! Nobel Prize media player (`nobelprize.org/mediaplayer/?id=<n>`, `mediaplayer.nobelprize.org/mediaplayer/?qid=<n>`):
//! the MP4 its JSON-LD names, with the caption, description and duration from the page's microdata.

use crate::extract::util::{abs_url, date_from_unix, host, html_unescape, jstr, json_ld, meta, parse_duration, path_parts, query_param, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use regex::Regex;

pub fn matches(url: &str) -> bool {
    matches!(host(url).as_str(), "nobelprize.org" | "mediaplayer.nobelprize.org")
        && path_parts(url).first().map(String::as_str) == Some("mediaplayer")
}

fn video_id(url: &str) -> Option<String> {
    ["id", "qid"]
        .iter()
        .find_map(|k| query_param(url, k))
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(|n| n.to_string())
}

/// `T26M` (as the page writes it) or `PT26M` as seconds.
fn duration(s: &str) -> Option<f64> {
    let s = s.trim();
    let iso = if s.starts_with('T') { format!("P{s}") } else { s.to_string() };
    parse_duration(&iso)
}

fn description(html: &str) -> Option<String> {
    let re = Regex::new(r#"(?s)<span[^>]+itemprop=["']description["'][^>]*>(.*?)</span>"#).ok()?;
    let raw = re.captures(html)?.get(1)?.as_str();
    let tags = Regex::new(r"<[^>]+>").ok()?;
    let text = html_unescape(tags.replace_all(raw, " ").trim());
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    (!text.is_empty()).then_some(text)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let key = if query_param(url, "qid").is_some() && query_param(url, "id").is_none() { "qid" } else { "id" };
    let page = format!("https://mediaplayer.nobelprize.org/mediaplayer/?{key}={id}");
    let (_, html) = http.get_text(&page, &[]).await?;
    let ld = json_ld(&html).into_iter().find(|v| jstr(v, &["contentUrl"]).is_some()).unwrap_or_default();
    let src = jstr(&ld, &["contentUrl"]).ok_or_else(|| ExtractError::unavailable("Nobel Prize media player: no video on this page"))?;
    let mut f = Format::http("mp4", &abs_url(&src), "mp4");
    if src.contains(".m3u8") {
        f = Format::hls("hls", &src);
    }
    // The JSON-LD's name/description are unfilled template slots (`$vid_title`); the microdata has the real ones.
    let title = meta(&html, &["caption"]).map(|t| t.trim().to_string())
        .or_else(|| jstr(&ld, &["name"]).filter(|n| !n.starts_with('$')))
        .unwrap_or_else(|| id.clone());
    let ts = jstr(&ld, &["uploadDate"]).and_then(|d| unix_from_iso(&d));
    let thumb = jstr(&ld, &["thumbnail_url"]).or_else(|| jstr(&ld, &["thumbnailUrl"])).map(|t| abs_url(&t));
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title,
        extractor: "NobelPrize".into(),
        webpage_url: page,
        description: description(&html),
        duration: meta(&html, &["duration"]).and_then(|d| duration(&d)),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnail: thumb,
        formats: vec![f],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert!(matches("https://www.nobelprize.org/mediaplayer/?id=2636"));
        assert!(matches("https://mediaplayer.nobelprize.org/mediaplayer/?qid=12693"));
        assert!(!matches("https://www.nobelprize.org/prizes/physics/2016/summary/"));
        assert_eq!(video_id("https://www.nobelprize.org/mediaplayer/?id=2636").as_deref(), Some("2636"));
        assert_eq!(video_id("https://mediaplayer.nobelprize.org/mediaplayer/?qid=12693").as_deref(), Some("12693"));
        assert_eq!(video_id("https://www.nobelprize.org/mediaplayer/"), None);
    }

    #[test]
    fn parsing() {
        assert_eq!(duration("T26M"), Some(1560.0));
        assert_eq!(duration("PT1H"), Some(3600.0));
        let html = r#"<span class="x" itemprop="description">Announcement <b>by</b> Professor &amp; co.</span>"#;
        assert_eq!(description(html).as_deref(), Some("Announcement by Professor & co."));
        assert_eq!(unix_from_iso("2017-09-08 15:16:33"), Some(1504883793));
    }
}
