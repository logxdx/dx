//! iVoox podcast episodes (`ivoox.com/[xx/]<slug>_rf_<id>_1.html`, `go.ivoox.com/rf/<id>`), as yt-dlp's Ivoox
//! extractor: the vcore-web API's download link, and the episode's data (title, description, date, duration, tags,
//! media links) from the same vcore-web API the page's Nuxt store is filled from; the page's `data-prm-*`
//! attributes, JSON-LD and Open Graph tags fill in when the page answers.

use super::common::{audio_format, rx, search};
use crate::extract::util::{date_from_unix, host, html_unescape, json_ld, jnum, jstr, meta, path_parts, unix_from_iso, url_join};
use crate::extract::{ExtractError, Extracted, Http, Media, Result};
use serde_json::Value;

const API: &str = "https://vcore-web.ivoox.com/v1/public/audios";

fn audio_id(url: &str) -> Option<String> {
    match host(url).as_str() {
        "ivoox.com" => {
            let last = path_parts(url).last()?.clone();
            search(r"^[^/?#]+_rf_([0-9]+)_1\.html$", &last)
        }
        "go.ivoox.com" => match path_parts(url).as_slice() {
            [rf, id] if rf == "rf" && id.chars().all(|c| c.is_ascii_digit()) => Some(id.clone()),
            _ => None,
        },
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    audio_id(url).is_some()
}

fn attr(html: &str, name: &str) -> Option<String> {
    search(&format!(r#"data-prm-{name}="([^"]+)""#), html).map(|s| html_unescape(&s))
}

fn geo() -> ExtractError {
    ExtractError::new("GEO_BLOCKED", "iVoox is not available from your country (try --proxy)")
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = audio_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let data: Value = match http.get_json(&format!("{API}/{id}"), &[("Referer", url)]).await {
        Ok(d) => d["data"].clone(),
        Err(e) if e.code == "GEO_BLOCKED" => return Err(geo()),
        Err(e) if e.code == "NOT_FOUND" => return Err(ExtractError::unavailable(format!("iVoox: no episode {id}"))),
        Err(_) => Value::Null,
    };
    let dl = http.get_json(&format!("{API}/{id}/download-url"), &[("Referer", url)]).await.unwrap_or_default();
    let (page_url, html) = match http.get_text(url, &[]).await {
        Ok(p) => p,
        Err(e) if e.code == "GEO_BLOCKED" && data.is_null() => return Err(geo()),
        Err(_) => (jstr(&data, &["url"]).map(|u| url_join("https://www.ivoox.com", &u)).unwrap_or_else(|| url.to_string()), String::new()),
    };
    let mut links: Vec<String> = Vec::new();
    let mut add = |p: String| {
        let u = url_join("https://www.ivoox.com", &p.replace("\\/", "/"));
        if !links.contains(&u) {
            links.push(u);
        }
    };
    if let Some(u) = jstr(&dl, &["data", "downloadUrl"]) {
        add(u);
    }
    for k in ["downloadUrl", "mediaUrl"] {
        if let Some(u) = jstr(&data, &[k]) {
            add(u);
        }
    }
    for c in rx(r#""(?:downloadUrl|mediaUrl)"\s*:\s*"([^"]+)""#).captures_iter(&html) {
        add(c[1].to_string());
    }
    if links.is_empty() {
        if data["audioPaid"].as_bool() == Some(true) {
            return Err(ExtractError::login("iVoox: this episode is for the podcast's paying fans"));
        }
        return Err(ExtractError::unavailable("iVoox gave no audio link for this episode"));
    }
    // iVoox answers 451 for its audio files outside the countries it serves.
    if let Err(e) = http.probe(&links[0], &[("Referer", &page_url)]).await {
        if e.code == "GEO_BLOCKED" {
            return Err(geo());
        }
    }
    let formats = links.iter().enumerate().map(|(i, u)| audio_format(&format!("audio-{i}"), u, None).header("Referer", &page_url)).collect();
    let ld = json_ld(&html).into_iter().find(|v| v.get("name").is_some() || v.get("headline").is_some()).unwrap_or_default();
    let ts = jstr(&data, &["uploadDate"])
        .or_else(|| attr(&html, "pubdate"))
        .or_else(|| jstr(&ld, &["datePublished"]))
        .and_then(|t| unix_from_iso(&t));
    let title = jstr(&data, &["title"])
        .or_else(|| attr(&html, "title"))
        .or_else(|| jstr(&ld, &["name"]))
        .or_else(|| meta(&html, &["og:title"]))
        .unwrap_or_else(|| id.clone());
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title,
        extractor: "ivoox".into(),
        webpage_url: page_url,
        uploader: jstr(&data, &["user", "name"]).or_else(|| attr(&html, "author")),
        channel: jstr(&data, &["program", "name"]).or_else(|| attr(&html, "podname")),
        description: jstr(&data, &["description"]).or_else(|| meta(&html, &["og:description", "description"])),
        thumbnail: jstr(&data, &["image"]).or_else(|| meta(&html, &["og:image"])),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jnum(&data, &["duration"]),
        view_count: jnum(&data, &["views"]).map(|v| v as u64),
        like_count: jnum(&data, &["likes"]).map(|v| v as u64),
        tags: data["tags"].as_array().into_iter().flatten().filter_map(|t| jstr(t, &["name"])).collect(),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids() {
        assert_eq!(audio_id("https://www.ivoox.com/dex-08x30-rostros-del-mal-los-asesinos-en-audios-mp3_rf_143594959_1.html").as_deref(), Some("143594959"));
        assert_eq!(audio_id("https://go.ivoox.com/rf/143594959").as_deref(), Some("143594959"));
        assert_eq!(audio_id("https://www.ivoox.com/en/campodelgas-28-03-2025-audios-mp3_rf_144036942_1.html").as_deref(), Some("144036942"));
        assert_eq!(audio_id("https://www.ivoox.com/podcast-dias-extranos_sq_f1.html"), None);
    }

    #[test]
    fn attrs() {
        let h = r#"<div data-prm-title="A &amp; B" data-prm-author="X"></div>"#;
        assert_eq!(attr(h, "title").as_deref(), Some("A & B"));
        assert_eq!(attr(h, "author").as_deref(), Some("X"));
    }
}
