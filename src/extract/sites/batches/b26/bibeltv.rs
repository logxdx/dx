//! Bibel TV (German Christian broadcaster): a Mediathek video (`bibeltv.de/mediathek/videos/<crn>-<slug>`), whose
//! page data (Next.js) gives the details and whose streams come from the Mediathek API (with the web player's public
//! token); a series (`bibeltv.de/mediathek/serien/<crn>-<slug>`) as a playlist of its videos; and the live channels
//! (`bibeltv.de/livestreams/<name>`) with their HLS. Licensed programmes play only in Germany, Austria and Switzerland.

use super::common::{captures, media, next_data, next_flight, og_title, search_html};
use crate::extract::util::{date_from_unix, json_at, jnum, jstr, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Playlist, Result};
use serde_json::Value;

const VIDEO: &str = r"^https?://(?:www\.)?bibeltv\.de/mediathek/videos/(\d+)[\w-]+";
const SERIES: &str = r"^https?://(?:www\.)?bibeltv\.de/mediathek/serien/(\d+)[\w-]+";
const LIVE: &str = r"^https?://(?:www\.)?bibeltv\.de/livestreams/([\w-]+)";
const API: &str = "https://www.bibeltv.de/mediathek/api";
/// The Mediathek web player's public API key (shipped in its script).
const AUTH: &str = "j88bRXY8DsEqJ9xmTdWhrByVi5Hm";

pub fn matches(url: &str) -> bool {
    captures(VIDEO, url).is_some() || captures(SERIES, url).is_some() || captures(LIVE, url).is_some()
}

/// The object after the first `"<key>":{"id"` in the page's data (the old `__NEXT_DATA__` or the app router's
/// flight data).
fn page_object(html: &str, key: &str, legacy: &[&str]) -> Option<Value> {
    if let Some(v) = next_data(html).and_then(|d| crate::extract::util::jpath(&d, legacy).cloned()).filter(|v| v.is_object()) {
        return Some(v);
    }
    let text = next_flight(html);
    let start = text.find(&format!("\"{key}\":{{\"id\""))? + key.len() + 3;
    json_at(&text, start)
}

fn stream_formats(urls: &[Value]) -> Vec<Format> {
    let mut out = Vec::new();
    for v in urls {
        let Some(u) = jstr(v, &["src"]).filter(|u| u.starts_with("http")) else { continue };
        let n = out.len();
        out.push(if u.contains(".m3u8") {
            Format::hls(&format!("hls-{n}"), &u)
        } else if u.contains(".mpd") {
            Format::dash(&format!("dash-{n}"), &u)
        } else if u.contains(".mp4") {
            Format::http(&format!("mp4-{n}"), &u, "mp4")
        } else {
            continue;
        });
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(id) = captures(LIVE, url).and_then(|c| c[1].clone()) {
        let (page_url, html) = http.get_text(url, &[]).await?;
        let hls = search_html(&html, &[r#"<hls-video\b[^>]*\bsrc="([^"]+\.m3u8[^"]*)""#, r#"streamUrlHls\s*:\s*"([^"]+)""#, r#"\\"src\\":\\"(https://[^\\"]+\.m3u8[^\\"]*)"#])
            .ok_or_else(|| ExtractError::unavailable("Bibel TV: no stream on this page"))?;
        let title = search_html(&html, &[r"<h1[^>]*>([^<]+)</h1>"]).or_else(|| og_title(&html)).unwrap_or_else(|| id.clone());
        let mut m = media(&id, &title, "bibeltv:live", &page_url, vec![Format::hls("hls", &hls)]);
        m.is_live = Some(true);
        return Ok(Extracted::Video(m));
    }
    if let Some(crn) = captures(SERIES, url).and_then(|c| c[1].clone()) {
        let (_, html) = http.get_text(url, &[]).await?;
        let serie = page_object(&html, "serie", &["props", "pageProps", "seriePageData"])
            .ok_or_else(|| ExtractError::unavailable("Bibel TV: no series data on this page"))?;
        let entries = serie["videos"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| {
                let slug = jstr(v, &["slug"])?;
                Some(Entry {
                    url: format!("https://www.bibeltv.de/mediathek/videos/{slug}"),
                    id: jstr(v, &["crn"]),
                    title: jstr(v, &["title"]),
                    duration: jnum(v, &["duration"]).map(|d| d / 1000.0),
                    uploader: None,
                })
            })
            .collect();
        return Ok(Extracted::Playlist(Playlist {
            id: crn.clone(),
            title: jstr(&serie, &["title"]).unwrap_or(crn),
            extractor: "bibeltv:series".into(),
            webpage_url: url.into(),
            uploader: None,
            entries,
        }));
    }
    let crn = captures(VIDEO, url).and_then(|c| c[1].clone()).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page_url, html) = http.get_text(url, &[]).await?;
    let data = page_object(&html, "video", &["props", "pageProps", "videoPageData", "videos", "0"])
        .ok_or_else(|| ExtractError::unavailable("Bibel TV: no video data on this page"))?;
    if data["drm"].as_bool() == Some(true) {
        return Err(ExtractError::drm("Bibel TV"));
    }
    let api_id = jstr(&data, &["id"]).unwrap_or_else(|| crn.clone());
    let (status, d) = http.get_json_status(&format!("{API}/video/{api_id}"), &[("Authorization", AUTH)]).await?;
    let urls = d["video"]["videoUrls"].as_array().cloned().unwrap_or_default();
    let formats = stream_formats(&urls);
    if formats.is_empty() {
        return Err(if status == 403 || status == 451 {
            ExtractError::new("GEO_BLOCKED", "Bibel TV: this video plays only in Germany, Austria and Switzerland (try --proxy)")
        } else {
            ExtractError::unavailable("Bibel TV: the Mediathek API gave no streams for this video")
        });
    }
    let mut m = media(&jstr(&data, &["crn"]).unwrap_or(crn), &jstr(&data, &["title"]).unwrap_or_default(), "bibeltv:video", &page_url, formats);
    m.description = jstr(&data, &["description"]).or_else(|| jstr(&data, &["descriptionLong"]));
    m.duration = jnum(&data, &["duration"]).map(|d| d / 1000.0);
    m.timestamp = jstr(&data, &["schedulingStart"]).and_then(|s| unix_from_iso(&s));
    m.upload_date = m.timestamp.map(date_from_unix);
    m.view_count = jnum(&data, &["viewCount"]).map(|n| n as u64);
    m.like_count = jnum(&data, &["likeCount"]).map(|n| n as u64);
    m.thumbnail = data["images"].as_array().and_then(|a| a.iter().find_map(|i| jstr(i, &["url"])));
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_page_data() {
        assert_eq!(captures(VIDEO, "https://www.bibeltv.de/mediathek/videos/344436-alte-wege").unwrap()[1].as_deref(), Some("344436"));
        assert!(matches("https://www.bibeltv.de/mediathek/serien/333485-ein-wunder-fuer-jeden-tag"));
        assert!(matches("https://www.bibeltv.de/livestreams/bibeltv/"));
        assert!(matches("https://www.bibeltv.de/livestreams/impuls/"));
        assert!(!matches("https://www.bibeltv.de/mediathek/"));
        let html = r#"<script>self.__next_f.push([1,"x:[\"$\",{\"video\":{\"id\":22420,\"crn\":\"344436\",\"drm\":false,\"title\":\"Alte Wege\"},\"fallback\":1}]"])</script>"#;
        let v = page_object(html, "video", &["props"]).unwrap();
        assert_eq!((v["id"].as_i64(), v["title"].as_str()), (Some(22420), Some("Alte Wege")));
        let f = stream_formats(&serde_json::from_str::<Vec<Value>>(r#"[{"src":"https://x/a.m3u8"},{"src":"https://x/a.mp4"},{"src":"x"}]"#).unwrap());
        assert_eq!(f.len(), 2);
    }
}
