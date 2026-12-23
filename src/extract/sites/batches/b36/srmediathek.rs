//! SR Mediathek, Saarländischer Rundfunk (`sr-mediathek.de/index.php?...&id=<n>`): the page's ARD player names its
//! media collection (`data-mediacollection-ardplayer`), an ARD-player document (`_mediaArray` of streams per quality:
//! the "auto" HLS master and MP4/MP3 files); the page gives title, channel, series, date and duration. Films that
//! may only be shown in Germany answer GEO_BLOCKED from elsewhere.

use super::common::{attr, clean_html, re, search, search_html};
use crate::extract::util::{abs_url, jnum, jstr, meta, parse_duration, url_ext, url_join};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

fn video_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?sr-mediathek\.de/index\.php\?.*?&id=(\d+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// Formats of an ARD player media document (yt-dlp's `ARDMediathekBaseIE._extract_formats`).
fn ard_formats(mi: &Value) -> Vec<Format> {
    let audio = mi["_type"].as_str() == Some("audio");
    let mut out: Vec<Format> = Vec::new();
    for (num, media) in mi["_mediaArray"].as_array().into_iter().flatten().enumerate() {
        for s in media["_mediaStreamArray"].as_array().into_iter().flatten() {
            let quality = match &s["_quality"] {
                Value::String(q) => q.clone(),
                Value::Number(n) => n.to_string(),
                _ => String::new(),
            };
            let urls: Vec<String> = match &s["_stream"] {
                Value::String(u) => vec![u.clone()],
                Value::Array(a) => a.iter().filter_map(|u| u.as_str().map(str::to_string)).collect(),
                _ => vec![],
            };
            for u in urls.iter().map(|u| abs_url(u)).filter(|u| u.starts_with("http")) {
                if out.iter().any(|f| f.url == u) {
                    continue;
                }
                let ext = url_ext(&u).unwrap_or_else(|| "mp4".into());
                if ext == "m3u8" || ext == "f4m" {
                    if quality == "auto" && ext == "m3u8" {
                        out.push(Format::hls("hls", &u));
                    }
                    continue;
                }
                let mut f = Format::http(&format!("a{num}-{ext}-{quality}"), &u, &ext);
                if let Some(c) = regex::Regex::new(r"_(\d+)x(\d+)\.mp4$").ok().and_then(|r| r.captures(&u)) {
                    f.width = c[1].parse().ok();
                    f.height = c[2].parse().ok();
                }
                f.preference = quality.parse::<i32>().ok();
                if audio {
                    f.vcodec = Some("none".into());
                    f.acodec = super::common::audio_codec(&ext).map(str::to_string);
                }
                out.push(f);
            }
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page, html) = http.get_text(url, &[]).await?;
    let description = meta(&html, &["og:description", "description"]);
    if description.as_deref() == Some("Der gewünschte Beitrag ist leider nicht mehr vorhanden.") {
        return Err(ExtractError::unavailable(format!("SR Mediathek: video {id} is no longer available")));
    }
    let player_tag = search(&html, &[&format!(r#"(<div[^>]*\bid="player{id}"[^>]*>)"#)]).unwrap_or_default();
    let mc = attr(&player_tag, "data-mediacollection-ardplayer").ok_or_else(|| ExtractError::unavailable("SR Mediathek: no player on this page"))?;
    let mi = http.get_json(&url_join(&page, &mc), &[]).await?;
    let formats = ard_formats(&mi);
    if formats.is_empty() {
        if html.contains("\"fsk\"") {
            return Err(ExtractError::unavailable("SR Mediathek: this video is only available after 20:00"));
        }
        if mi["_geoblocked"].as_bool() == Some(true) {
            return Err(ExtractError::new("GEO_BLOCKED", "SR Mediathek: this video is only available in Germany"));
        }
        return Err(ExtractError::unavailable("SR Mediathek: no media"));
    }
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    if let Some(s) = jstr(&mi, &["_subtitleUrl"]) {
        let s = abs_url(&s);
        subtitles.insert(
            "de".into(),
            vec![
                Subtitle { url: format!("{}.vtt", s.replace("/ebutt/", "/webvtt/")), ext: "vtt".into(), name: None },
                Subtitle { url: s, ext: "ttml".into(), name: None },
            ],
        );
    }
    let article = search(&html, &[r#"(?s)class="article__content".*?<p>(.*?)</p>"#]).map(|a| clean_html(&a)).unwrap_or_default();
    let date = regex::Regex::new(r"(\d{2})\.(\d{2})\.(\d{4})")
        .ok()
        .and_then(|r| r.captures(&article))
        .map(|c| format!("{}{}{}", &c[3], &c[2], &c[1]));
    let cls = "teaser__image__caption__text teaser__image__caption__text--";
    let series = search_html(&html, &[&format!(r#"class="{cls}headline">([^<]+)<"#)]);
    let channel = search_html(&html, &[&format!(r#"class="{cls}subheadline">([^<]+)<"#)])
        .map(|c| c.split('|').next().unwrap_or("").trim().to_string())
        .filter(|c| !c.is_empty())
        .or_else(|| search(&article, &[r"\|\s*([^|(]+?)\s*-\s*\(c\)"]));
    Ok(Extracted::Video(Media {
        title: search_html(&html, &[r#"class="ardplayer-title">([^<]+)<"#])
            .or_else(|| jstr(&mi, &["_title"]))
            .unwrap_or_else(|| id.clone()),
        id,
        extractor: "sr:mediathek".into(),
        webpage_url: page,
        description,
        channel,
        uploader: series,
        duration: search(&article, &[r"(\d{2}:\d{2}:\d{2})"]).and_then(|d| parse_duration(&d)).or_else(|| jnum(&mi, &["_duration"])),
        upload_date: date,
        thumbnail: jstr(&mi, &["_previewImage"]).map(|t| abs_url(&t)),
        is_live: mi["_isLive"].as_bool().filter(|l| *l),
        formats,
        subtitles,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_media_info() {
        assert_eq!(video_id("https://www.sr-mediathek.de/index.php?seite=7&id=31406&pnr=&tbl=pf").as_deref(), Some("31406"));
        assert!(!matches("https://www.sr-mediathek.de/index.php?seite=8&sen=SR3_KKK_A"));
        let mi = serde_json::json!({"_type":"video","_mediaArray":[{"_mediaStreamArray":[
            {"_quality":"auto","_stream":"https://srod-vh.akamaihd.net/i/x/master.m3u8"},
            {"_quality":0,"_stream":["https://srod-vh.akamaihd.net/i/x,M,.mp4.csmil/master.m3u8","https://srstorage01-a.akamaihd.net/Video/x_M.mp4"]}]}]});
        let f = ard_formats(&mi);
        assert_eq!(f.len(), 2);
        assert_eq!(f[0].format_id, "hls");
        assert_eq!(f[1].format_id, "a0-mp4-0");
        let mi = serde_json::json!({"_type":"audio","_mediaArray":[{"_mediaStreamArray":[{"_quality":1,"_stream":"https://s/a.mp3"}]}]});
        assert_eq!(ard_formats(&mi)[0].acodec.as_deref(), Some("mp3"));
    }
}
