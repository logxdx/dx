//! CTV News (`ctvnews.ca` and its regional sites): clips (`/video/c<id>`, `video?clipId=<id>`), playlists and bins
//! (`video?playlistId=1.xxx`, `?binId=1.xxx`) and articles (`...-1.<id>`, and the newer `/<section>/article/<slug>/`
//! pages), all played through Bell Media's 9c9media content API (`capi.9c9media.com`), which also serves Canada only
//! for some clips.

use crate::extract::util::{jnum, jstr, unix_from_iso, date_from_unix};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle, Thumbnail};
use regex::Regex;
use std::collections::BTreeMap;
use std::sync::OnceLock;

const BASE: &str = r"^https?://(?:[^./]+\.)?ctvnews\.ca/";

fn res() -> &'static Vec<Regex> {
    static RE: OnceLock<Vec<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        [
            r"video/c(?P<id>\d{5,})",
            r"video(?:-gallery)?/?\?clipId=(?P<id>\d{5,})",
            r"video/?\?(?:playlist|bin)Id=(?P<id>\d\.\d{5,})",
            // yt-dlp's `(?!video/)[^?#]*?(?P<id>\d\.\d{5,})/?(?:$|[?#])`, without the look-ahead (checked in code).
            r"(?P<path>[^?#]*?)(?P<id>\d\.\d{5,})/?(?:$|[?#])",
            r"(?P<path>[^?#]+)\?binId=(?P<id>\d\.\d{5,})",
            // The site's current article pages.
            r"(?P<path>(?:[^/?#]+/)*article/)(?P<id>[^/?#]+)/?(?:$|[?#])",
        ]
        .iter()
        .map(|p| Regex::new(&format!("{BASE}{p}")).unwrap())
        .collect()
    })
}

/// The page or clip id of a link.
fn page_id(url: &str) -> Option<String> {
    for r in res() {
        if let Some(c) = r.captures(url) {
            if c.name("path").is_some_and(|p| p.as_str().starts_with("video/")) {
                continue;
            }
            return Some(c["id"].to_string());
        }
    }
    None
}

pub fn matches(url: &str) -> bool {
    page_id(url).is_some()
}

fn is_clip_id(s: &str) -> bool {
    s.len() >= 5 && s.bytes().all(|b| b.is_ascii_digit())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let mut id = page_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    if let Some(frag) = url.split_once('#').map(|(_, f)| f).filter(|f| is_clip_id(f)) {
        id = frag.to_string();
    }
    if is_clip_id(&id) {
        return ninecninemedia(http, "ctvnews_web", &id, url).await.map(Extracted::Video);
    }
    let mut clips = Vec::new();
    if id.starts_with(|c: char| c.is_ascii_digit()) && id.contains('.') {
        let ajax = format!("https://www.ctvnews.ca/{id}?ot=example.AjaxPageLayout.ot&maxItemsPerPage=1000000");
        if let Ok((_, p)) = http.get_text(&ajax, &[]).await {
            clips = clip_ids(&p);
        }
    }
    if clips.is_empty() {
        let (_, p) = http.get_text(url.split('#').next().unwrap_or(url), &[]).await?;
        clips = clip_ids(&p);
    }
    let entries = clips
        .into_iter()
        .map(|c| Entry { url: format!("https://www.ctvnews.ca/video/c{c}"), id: Some(c), ..Default::default() })
        .collect();
    Ok(Extracted::Playlist(Playlist { id: id.clone(), title: id, extractor: "CTVNews".into(), webpage_url: url.into(), entries, ..Default::default() }))
}

/// The 9c9media clip ids a page names, in order, once each.
fn clip_ids(page: &str) -> Vec<String> {
    static RES: OnceLock<[Regex; 3]> = OnceLock::new();
    let [clip, auth, axis] = RES.get_or_init(|| {
        [
            Regex::new(r"clip\.id\s*=\s*(\d+);").unwrap(),
            Regex::new(r#"getAuthStates\("([\d+,]+)""#).unwrap(),
            Regex::new(r#"axis[_-]?[iI]d(?:"|&quot;|\\")\s*:\s*(?:"|&quot;|\\")?(\d{5,})"#).unwrap(),
        ]
    });
    fn push(out: &mut Vec<String>, s: &str) {
        if is_clip_id(s) && !out.iter().any(|x| x == s) {
            out.push(s.to_string());
        }
    }
    let mut out: Vec<String> = Vec::new();
    for c in clip.captures_iter(page) {
        push(&mut out, &c[1]);
    }
    if out.is_empty() {
        if let Some(c) = auth.captures(page) {
            c[1].split(',').for_each(|s| push(&mut out, s));
        }
    }
    if out.is_empty() {
        for c in axis.captures_iter(page) {
            push(&mut out, &c[1]);
        }
    }
    out
}

/// A clip of Bell Media's 9c9media content API (`9c9media:<destination>:<id>` in yt-dlp).
pub async fn ninecninemedia(http: &Http, destination: &str, content_id: &str, url: &str) -> Result<Media> {
    let api = format!("https://capi.9c9media.com/destinations/{destination}/platforms/desktop/contents/{content_id}/");
    let content = http.get_json(&format!("{api}?$include=%5BMedia.Name,Season,ContentPackages.Duration,ContentPackages.Id%5D"), &[]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable(format!("CTV News: clip {content_id} is gone")),
        _ => e,
    })?;
    let title = jstr(&content, &["Name"]).unwrap_or_else(|| content_id.to_string());
    let pkg_id = jnum(&content, &["ContentPackages", "0", "Id"]).map(|n| n as u64).ok_or_else(|| ExtractError::unavailable("CTV News: this clip has no media"))?;
    let pkg_url = format!("{api}contentpackages/{pkg_id}/");
    let pkg = http.get_json(&format!("{pkg_url}?$include=%5BHasClosedCaptions%5D"), &[]).await?;
    if pkg["Constraints"]["Security"]["Type"].as_str().is_some_and(|t| !t.is_empty()) {
        return Err(ExtractError::drm("CTV News"));
    }
    if pkg["Constraints"]["Geo"]["Allowed"].as_bool() == Some(false) {
        return Err(ExtractError::new("GEO_BLOCKED", "CTV News: this clip plays only in Canada"));
    }
    let mut subtitles = BTreeMap::new();
    if pkg["HasClosedCaptions"].as_bool() == Some(true) {
        subtitles.insert(
            "en".to_string(),
            vec![
                Subtitle { url: format!("{pkg_url}manifest.vtt"), ext: "vtt".into(), name: None },
                Subtitle { url: format!("{pkg_url}manifest.srt"), ext: "srt".into(), name: None },
            ],
        );
    }
    let thumbnails: Vec<Thumbnail> = content["Images"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| Some(Thumbnail { url: jstr(i, &["Url"])?, width: jnum(i, &["Width"]).map(|w| w as u32), height: jnum(i, &["Height"]).map(|h| h as u32) }))
        .collect();
    let ts = jstr(&content, &["BroadcastDateTime"]).or(jstr(&pkg, &["ScheduleStartDateTime"])).and_then(|t| unix_from_iso(&t));
    Ok(Media {
        id: content_id.to_string(),
        title,
        extractor: "9c9media".into(),
        webpage_url: url.into(),
        description: jstr(&content, &["Desc"]).or(jstr(&content, &["ShortDesc"])),
        duration: jnum(&pkg, &["Duration"]).or(jnum(&content, &["ContentPackages", "0", "Duration"])),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        channel: jstr(&content, &["Media", "Name"]),
        tags: content["Tags"].as_array().into_iter().flatten().filter_map(|t| jstr(t, &["Name"])).collect(),
        thumbnail: thumbnails.iter().max_by_key(|t| t.width.unwrap_or(0)).map(|t| t.url.clone()),
        thumbnails,
        subtitles,
        formats: vec![Format::hls("hls", &format!("{pkg_url}manifest.m3u8"))],
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        let ids = [
            ("http://www.ctvnews.ca/video?clipId=901995", "901995"),
            ("https://barrie.ctvnews.ca/video/c3030933-here_s-what_s-making-news-for-nov--15?binId=1272429", "3030933"),
            ("http://www.ctvnews.ca/video?playlistId=1.2966224", "1.2966224"),
            ("http://www.ctvnews.ca/video?binId=1.2876780", "1.2876780"),
            ("https://www.ctvnews.ca/it-s-been-23-years-since-toronto-called-in-the-army-after-a-major-snowstorm-1.5736957", "1.5736957"),
            ("https://www.ctvnews.ca/business/respondents-to-bank-of-canada-questionnaire-largely-oppose-creating-a-digital-loonie-1.6665797", "1.6665797"),
            ("https://stox.ctvnews.ca/video-gallery?clipId=582589", "582589"),
            ("https://ottawa.ctvnews.ca/features/regional-contact/regional-contact-archive?binId=1.1164587#3023759", "1.1164587"),
            ("http://www.ctvnews.ca/1.810401", "1.810401"),
            ("http://vancouverisland.ctvnews.ca/video?clipId=761241", "761241"),
            ("https://www.ctvnews.ca/business/article/respondents-to-bank-of-canada-questionnaire/", "respondents-to-bank-of-canada-questionnaire"),
        ];
        for (u, id) in ids {
            assert_eq!(page_id(u).as_deref(), Some(id), "{u}");
        }
        assert!(!matches("https://www.ctvnews.ca/"));
        assert!(!matches("https://www.ctvnews.ca/politics"));
    }

    #[test]
    fn page_clips() {
        assert_eq!(clip_ids("clip.id = 12345; clip.id = 12345; clip.id=67890;"), vec!["12345", "67890"]);
        assert_eq!(clip_ids(r#"getAuthStates("11111,22222")"#), vec!["11111", "22222"]);
        assert_eq!(clip_ids(r#"{"clips":[{"axisId":"2695026","axis_duration":"253"}]}"#), vec!["2695026"]);
        assert_eq!(clip_ids(r#"axis-ids="[{&quot;axisId&quot;:&quot;3023759&quot;}]""#), vec!["3023759"]);
    }
}
