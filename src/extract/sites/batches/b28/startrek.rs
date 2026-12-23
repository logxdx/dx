//! STAR TREK videos (`startrek.com[/en-ca|/en-un]/videos/<slug>`): the page's JSON-LD `VideoObject` names the MP4 and
//! the title; the Next.js flight data the rest (a YouTube id for videos hosted there, release time, subtitle file,
//! sub-headline and category).

use super::common::{page, re, set_time};
use crate::extract::util::{json_ld, jstr, parse_duration, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle};
use std::sync::OnceLock;

fn slug(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?startrek\.com(?:/en-(?:ca|un))?/videos/([^/?#]+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    slug(url).is_some()
}

/// A string field of the page's Next.js flight data (`\"key\":\"value\"` inside the pushed JS strings).
fn flight_str(html: &str, key: &str) -> Option<String> {
    let pat = format!(r#"\"{key}\":\""#);
    let start = html.find(&pat)? + pat.len();
    let end = start + html[start..].find(r#"\""#)?;
    let v = html[start..end].replace(r"\\u0026", "&").replace(r"&", "&");
    Some(v).filter(|s| !s.is_empty())
}

/// The first rich-text `text` after `\"key\":[`.
fn flight_text(html: &str, key: &str) -> Option<String> {
    let pat = format!(r#"\"{key}\":[{{"#);
    let start = html.find(&pat)? + pat.len();
    let rest = &html[start..start + html[start..].find(']').unwrap_or(html.len() - start)];
    flight_str(rest, "text")
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = slug(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page_url, html) = page(http, url, "STAR TREK").await?;
    // The video's own fields follow its `youtube_video_id` (the header's slices come before).
    let vd = html.find(r#"\"youtube_video_id\""#).map(|i| &html[i..]).unwrap_or(&html);
    if let Some(yt) = flight_str(vd, "youtube_video_id") {
        return Ok(Extracted::Url { url: format!("https://www.youtube.com/watch?v={yt}") });
    }
    let ld = json_ld(&html).into_iter().find(|v| v["@type"] == "VideoObject").unwrap_or_default();
    let src = jstr(&ld, &["contentUrl"])
        .or_else(|| flight_str(vd, "legacy_video_url"))
        .filter(|u| u.starts_with("http"))
        .ok_or_else(|| ExtractError::unavailable("STAR TREK: no video on this page"))?;
    let mut m = Media {
        id: id.clone(),
        title: jstr(&ld, &["name"]).unwrap_or(id),
        extractor: "startrek".into(),
        webpage_url: page_url,
        description: flight_text(vd, "content").or_else(|| jstr(&ld, &["description"]).filter(|d| !d.is_empty())),
        duration: jstr(&ld, &["duration"]).and_then(|d| parse_duration(&d)),
        thumbnail: ld["thumbnailUrl"].as_array().and_then(|a| a.first()).and_then(|v| v.as_str()).map(|u| u.split('?').next().unwrap_or(u).to_string()),
        tags: flight_str(vd, "category_name").map(|c| vec![c.to_uppercase()]).unwrap_or_default(),
        formats: vec![Format::http("mp4", &src, "mp4")],
        ..Default::default()
    };
    set_time(&mut m, flight_str(vd, "published").and_then(|p| unix_from_iso(&p)));
    if let Some(s) = flight_str(vd, "legacy_subtitle_file").filter(|s| s.starts_with("http")) {
        m.subtitles.insert("en".into(), vec![Subtitle { url: s, ext: "vtt".into(), name: None }]);
    }
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_flight() {
        assert!(matches("https://www.startrek.com/en-un/videos/official-trailer-star-trek-lower-decks-season-4"));
        assert!(matches("https://www.startrek.com/en-ca/videos/my-first-contact-senator-cory-booker"));
        assert!(matches("https://startrek.com/videos/x"));
        assert!(!matches("https://www.startrek.com/en-un/news/x"));
        let h = r#"push([1,"{\"youtube_video_id\":null,\"subhead\":[{\"type\":\"paragraph\",\"text\":\"Sub \\u0026 head\",\"spans\":[]}],\"published\":\"2023-07-22T13:40:00+0000\"}"])"#;
        assert_eq!(flight_str(h, "youtube_video_id"), None);
        assert_eq!(flight_str(h, "published").as_deref(), Some("2023-07-22T13:40:00+0000"));
        assert_eq!(flight_text(h, "subhead").as_deref(), Some("Sub & head"));
    }
}
