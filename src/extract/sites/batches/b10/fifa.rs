//! FIFA+ videos (`fifa.com/fifaplus/<lang>/watch/[.../]<id>`, now also `fifa.com/<lang>/watch/<id>`), as yt-dlp's
//! FifaIE reads them: FIFA's web API (the page's `preconnect` link) gives the video's details and the signed Uplynk
//! `preplay` parameters, and Uplynk's preplay answer names the HLS playlist. Uplynk refuses playback from some
//! countries, which answers GEO_BLOCKED.

use crate::extract::util::{date_from_unix, jnum, jstr, path_parts, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

const DEFAULT_API: &str = "https://cxm-api.fifa.com/fifaplusweb/api";

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn video_id(url: &str) -> Option<String> {
    if crate::extract::util::host(url) != "fifa.com" {
        return None;
    }
    let p = path_parts(url);
    let rest: &[String] = match p.first().map(String::as_str) {
        Some("fifaplus") => &p[1..],
        _ => &p,
    };
    let word = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || c == '_');
    match rest {
        [lang, watch, .., id] if lang.len() == 2 && watch == "watch" && word(id) && rest.len() >= 3 => Some(id.clone()),
        _ => None,
    }
}

fn preconnect(html: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"<link\b[^>]+\brel\s*=\s*"preconnect"[^>]+href\s*=\s*"([^"]+)""#).unwrap());
    re.captures(html).map(|c| c[1].trim_end_matches('/').to_string())
}

fn preplay_url(p: &Value) -> Option<String> {
    Some(format!(
        "https://content.uplynk.com/preplay/{}/multiple.json?{}&sig={}",
        jstr(p, &["contentId"])?,
        jstr(p, &["queryStr"])?,
        jstr(p, &["signature"])?
    ))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let api = match http.get_text(url, &[]).await {
        Ok((_, html)) => preconnect(&html).filter(|u| u.contains("api")).unwrap_or_else(|| DEFAULT_API.into()),
        Err(_) => DEFAULT_API.into(),
    };
    let details = http.get_json(&format!("{api}/sections/videoDetails/{id}"), &[]).await.unwrap_or_default();
    let player = http.get_json(&format!("{api}/videoPlayerData/{id}"), &[]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable(format!("FIFA+: no video {id}")),
        _ => e,
    })?;
    if player["requiresDRM"].as_bool() == Some(true) {
        return Err(ExtractError::drm("FIFA+"));
    }
    let pre = preplay_url(&player["preplayParameters"]).ok_or_else(|| ExtractError::unavailable("FIFA+: this video has no playback parameters"))?;
    let content = http.get_json(&pre, &[]).await.map_err(|e| match e.code {
        "HTTP_FORBIDDEN" => ExtractError::new("GEO_BLOCKED", "FIFA+: Uplynk refused playback from here (FIFA+ limits videos by country; try --proxy)"),
        _ => e,
    })?;
    let play = jstr(&content, &["playURL"]).ok_or_else(|| ExtractError::parse("FIFA+: Uplynk gave no playlist"))?;
    let ts = jstr(&details, &["dateOfRelease"]).and_then(|d| unix_from_iso(&d));
    let tags: Vec<String> = ["videoCategory", "videoSubcategory"].iter().filter_map(|k| jstr(&details, &[k])).collect();
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(&details, &["title"]).or_else(|| jstr(&player, &["title"])).unwrap_or(id),
        extractor: "Fifa".into(),
        webpage_url: url.to_string(),
        description: jstr(&details, &["description"]).or_else(|| jstr(&player, &["description"])),
        duration: jnum(&details, &["duration"]).or_else(|| jnum(&player, &["duration"])).map(f64::trunc),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnail: jstr(&details, &["backgroundImage", "src"]).or_else(|| jstr(&player, &["videoPosterImage", "src"])),
        tags,
        formats: vec![Format::hls("hls", &play)],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_preplay() {
        assert_eq!(video_id("https://www.fifa.com/fifaplus/en/watch/7on10qPcnyLajDDU3ntg6y").as_deref(), Some("7on10qPcnyLajDDU3ntg6y"));
        assert_eq!(video_id("https://www.fifa.com/fifaplus/pt/watch/movie/1cg5r5Qt6Qt12ilkDgb1sV").as_deref(), Some("1cg5r5Qt6Qt12ilkDgb1sV"));
        assert_eq!(video_id("https://www.fifa.com/en/watch/7on10qPcnyLajDDU3ntg6y").as_deref(), Some("7on10qPcnyLajDDU3ntg6y"));
        assert_eq!(video_id("https://www.fifa.com/en/tournaments"), None);
        assert_eq!(preconnect(r#"<link rel="preconnect" href="https://cxm-api.fifa.com/fifaplusweb/api">"#).as_deref(), Some("https://cxm-api.fifa.com/fifaplusweb/api"));
        let p = serde_json::json!({"contentId": "8cf3", "queryStr": "v=2&exp=1", "signature": "a24b"});
        assert_eq!(preplay_url(&p).as_deref(), Some("https://content.uplynk.com/preplay/8cf3/multiple.json?v=2&exp=1&sig=a24b"));
    }
}
