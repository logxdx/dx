//! Web of Stories (`webofstories.com/play/<speaker>/<n>` or `/play/<id>`, and a speaker's whole series at
//! `/playAll/<speaker>`): a story's MP4 is the page's `og:video` (on the CloudFront CDN), or the mobile file built from
//! the embed-code parameters as the site's `player.js` does.

use super::common::{find_all, search};
use crate::extract::util::{html_unescape, meta, path_parts};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};

const VIDEO_DOMAIN: &str = "http://eu-mobile.webofstories.com/";

enum Kind {
    Story(String),
    Speaker(String),
}

fn kind(url: &str) -> Option<Kind> {
    let u = url::Url::parse(url).ok()?;
    if u.host_str()?.trim_start_matches("www.") != "webofstories.com" {
        return None;
    }
    let p = path_parts(url);
    let digits = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
    match p.as_slice() {
        [k, id, ..] if k == "play" && digits(id) => Some(Kind::Story(id.clone())),
        [k, _, id, ..] if k == "play" && digits(id) => Some(Kind::Story(id.clone())),
        [k, who, ..] if k == "playAll" && !who.is_empty() => Some(Kind::Speaker(who.clone())),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// The `getEmbedCode(...)` arguments: (speaker id, story id, duration, speaker type, great life, file name).
fn embed_params(html: &str) -> Option<(String, String, Option<f64>, String, bool, String)> {
    let raw = search(html, &[r##"(?s)\$\("#embedCode"\)\.html\(getEmbedCode\((.*?)\)"##])?;
    let p: Vec<String> = raw.split(',').map(|s| s.trim_matches(|c: char| c == ' ' || c == '\r' || c == '\n' || c == '\t' || c == '\'').to_string()).collect();
    // `size` comes first in today's pages; yt-dlp's list (ten values) starts with it too.
    let p = if p.len() >= 10 { &p[p.len() - 10..] } else { return None };
    Some((p[1].clone(), p[2].clone(), p[3].parse().ok(), p[4].clone(), p[5] == "true", p[8].clone()))
}

fn legacy_mp4(speaker: &str, great_life: bool, speaker_type: &str, file: &str) -> String {
    if great_life {
        format!("{VIDEO_DOMAIN}lives/{speaker}/{file}.mp4")
    } else {
        let ms = if speaker_type.eq_ignore_ascii_case("ms") { "mini_sites/" } else { "" };
        format!("{VIDEO_DOMAIN}{ms}{speaker}/{file}.mp4")
    }
}

async fn story(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let (page_url, html) = http.get_text(url, &[]).await?;
    let params = embed_params(&html);
    let title = meta(&html, &["og:title"])
        .or_else(|| search(&html, &[r"(?s)<strong>Title:\s*</strong>(.+?)<"]).map(|t| html_unescape(t.trim())))
        .unwrap_or_else(|| id.to_string());
    let mut formats = Vec::new();
    if let Some(u) = meta(&html, &["og:video:secure_url", "og:video"]).filter(|u| u.ends_with(".mp4")) {
        formats.push(Format::http("mp4", &u, "mp4"));
    }
    if let Some((speaker, _, _, stype, great, file)) = &params {
        let u = legacy_mp4(speaker, *great, stype, file);
        if !formats.iter().any(|f| f.url == u) {
            let mut f = Format::http("mp4_sd", &u, "mp4");
            f.preference = Some(-1);
            formats.push(f);
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Web of Stories: no video on this page"));
    }
    Ok(Extracted::Video(Media {
        id: params.as_ref().map(|p| p.1.clone()).filter(|s| !s.is_empty()).unwrap_or_else(|| id.to_string()),
        title,
        extractor: "WebOfStories".into(),
        webpage_url: page_url,
        description: meta(&html, &["description"]),
        thumbnail: meta(&html, &["og:image"]),
        duration: params.as_ref().and_then(|p| p.2),
        formats,
        ..Default::default()
    }))
}

fn speaker_title(html: &str) -> Option<String> {
    if let Some(name) = search(html, &[r#"<div id="speakerName">\s*<span>([^<]+)</span>"#]) {
        let name = html_unescape(name.trim());
        return Some(match search(html, &[r#"<span id="primaryField">([^<]+)</span>"#]) {
            Some(f) => format!("{name} ({})", html_unescape(f.trim())),
            None => name,
        });
    }
    let t = search(html, &[r"<title>Play\s+all\s+stories\s*-\s*([^<]+?)\s*-\s*Web\s+of\s+Stories</title>"])?;
    let t = html_unescape(t.trim());
    Some(match search(html, &[r#"<span id="primaryField">([^<]+)</span>"#]) {
        Some(f) => format!("{t} ({})", html_unescape(f.trim())),
        None => t,
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Story(id) => story(http, url, &id).await,
        Kind::Speaker(who) => {
            let (page_url, html) = http.get_text(url, &[]).await?;
            let entries: Vec<Entry> = find_all(&html, r#"\bid=["']td_(\d+)"#)
                .into_iter()
                .map(|id| Entry { url: format!("https://www.webofstories.com/play/{id}"), id: Some(id), ..Default::default() })
                .collect();
            if entries.is_empty() {
                return Err(ExtractError::unavailable("Web of Stories: no stories on this page"));
            }
            Ok(Extracted::Playlist(Playlist {
                title: speaker_title(&html).unwrap_or_else(|| who.clone()),
                id: who,
                extractor: "WebOfStoriesPlaylist".into(),
                webpage_url: page_url,
                entries,
                ..Default::default()
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert!(matches!(kind("http://www.webofstories.com/play/hans.bethe/71"), Some(Kind::Story(i)) if i == "71"));
        assert!(matches!(kind("http://www.webofstories.com/play/55908"), Some(Kind::Story(i)) if i == "55908"));
        assert!(matches!(kind("http://www.webofstories.com/playAll/donald.knuth"), Some(Kind::Speaker(s)) if s == "donald.knuth"));
        assert!(!matches("https://www.webofstories.com/people"));
    }

    #[test]
    fn params() {
        let html = "$(\"#embedCode\").html(getEmbedCode(size,\n\t\t1038,\n\t\t17060,\n\t\t173,\n\t\t'GL',\n\t\ttrue,\n\t\t'https://x/1038.jpg',\n\t\t!true,\n\t\t'1',\n\t\t1));";
        let (speaker, story, dur, stype, great, file) = embed_params(html).unwrap();
        assert_eq!((speaker.as_str(), story.as_str(), dur, stype.as_str(), great, file.as_str()), ("1038", "17060", Some(173.0), "GL", true, "1"));
        assert_eq!(legacy_mp4("1038", true, "GL", "1"), "http://eu-mobile.webofstories.com/lives/1038/1.mp4");
        assert_eq!(legacy_mp4("55", false, "MS", "x"), "http://eu-mobile.webofstories.com/mini_sites/55/x.mp4");
    }

    #[test]
    fn speaker() {
        let html = "<title>Play all stories - Donald Knuth - Web of Stories</title><span id=\"primaryField\">Scientist</span>";
        assert_eq!(speaker_title(html).as_deref(), Some("Donald Knuth (Scientist)"));
    }
}
