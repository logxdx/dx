//! KiKA (ARD/ZDF children's channel): a video (`kika.de/<show>/videos/<id>`) through the site's JSON API, with its
//! MP4 renditions or HLS and German subtitles, and a show (`kika.de/<show>/<id>`) as a playlist of its videos, page by
//! page. Programmes licensed for Germany only play there (the CDN refuses them elsewhere).

use super::common::{captures, media, stream_format};
use crate::extract::util::{jnum, jstr, parse_duration, unix_from_iso, date_from_unix};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Playlist, Result, Subtitle};

const VIDEO: &str = r"^https?://(?:www\.)?kika\.de/[\w/-]+/videos/([a-z-]+\d+)";
const SHOW: &str = r"^https?://(?:www\.)?kika\.de/[\w-]+/([a-z-]+\d+)/?(?:[?#]|$)";
const API: &str = "https://www.kika.de/_next-api/proxy/v1";

pub fn matches(url: &str) -> bool {
    captures(VIDEO, url).is_some() || captures(SHOW, url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(c) = captures(VIDEO, url) {
        return video(http, url, c[1].as_deref().unwrap_or_default()).await;
    }
    let id = captures(SHOW, url).and_then(|c| c[1].clone()).ok_or_else(|| ExtractError::unsupported(url))?;
    let brand = http.get_json(&format!("{API}/brands/{id}"), &[]).await.map_err(not_found)?;
    let mut next = jstr(&brand, &["videoSubchannel", "videosPageUrl"]);
    let mut entries = Vec::new();
    for _ in 0..100 {
        let Some(page) = next.take() else { break };
        let d = http.get_json(&page, &[]).await?;
        for item in d["content"].as_array().into_iter().flatten() {
            let Some(vid) = jstr(item, &["id"]) else { continue };
            if jstr(item, &["api", "url"]).is_none() {
                continue;
            }
            let path = jstr(item, &["urlPath"]).unwrap_or_else(|| "/videos".into());
            entries.push(Entry {
                url: format!("https://www.kika.de{}/{vid}", path.trim_end_matches('/')),
                id: Some(vid),
                title: jstr(item, &["title"]),
                duration: jnum(item, &["duration"]),
                uploader: None,
            });
        }
        next = jstr(&d, &["links", "next"]).filter(|n| n.starts_with("http") && *n != page);
    }
    Ok(Extracted::Playlist(Playlist {
        id: id.clone(),
        title: jstr(&brand, &["title"]).unwrap_or(id),
        extractor: "KikaPlaylist".into(),
        webpage_url: url.into(),
        uploader: None,
        entries,
    }))
}

fn not_found(e: ExtractError) -> ExtractError {
    match e.code {
        "NOT_FOUND" => ExtractError::unavailable("KiKA: no such video or show"),
        _ => e,
    }
}

async fn video(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let doc = http.get_json(&format!("{API}/videos/{id}"), &[]).await.map_err(not_found)?;
    let assets_url = jstr(&doc, &["assets", "url"]).ok_or_else(|| ExtractError::unavailable("KiKA: this video has no streams"))?;
    let assets = http.get_json(&assets_url, &[]).await?;
    let mut formats: Vec<Format> = Vec::new();
    for a in assets["assets"].as_array().into_iter().flatten() {
        let Some(u) = jstr(a, &["url"]).filter(|u| u.starts_with("http")) else { continue };
        let mut f = stream_format(if u.contains(".m3u8") { "hls" } else { "mp4" }, &u);
        if f.protocol == crate::extract::Protocol::Https {
            f.width = jnum(a, &["frameWidth"]).map(|n| n as u32).filter(|n| *n > 0);
            f.height = jnum(a, &["frameHeight"]).map(|n| n as u32).filter(|n| *n > 0);
            f.filesize = jnum(a, &["fileSize"]).map(|n| n as u64).filter(|n| *n > 0);
            f.abr = jnum(a, &["bitrateAudio"]).filter(|n| *n > 0.0);
            f.format_id = format!("mp4-{}", jstr(a, &["profileName"]).unwrap_or_else(|| formats.len().to_string()));
            f.preference = Some(f.height.unwrap_or(0) as i32 / 100);
        }
        formats.push(f);
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("KiKA: this video has no streams (expired or not yet online)"));
    }
    let mut subtitles = std::collections::BTreeMap::new();
    if doc["hasSubtitle"].as_bool() == Some(true) {
        let mut subs = Vec::new();
        if let Some(u) = jstr(&assets, &["videoSubtitle"]).filter(|u| u.starts_with("http")) {
            subs.push(Subtitle { url: u, ext: "ttml".into(), name: None });
        }
        if let Some(u) = jstr(&assets, &["webvttUrl"]).filter(|u| u.starts_with("http")) {
            subs.push(Subtitle { url: u, ext: "vtt".into(), name: None });
        }
        if !subs.is_empty() {
            subtitles.insert("de".to_string(), subs);
        }
    }
    let ts = jstr(&doc, &["date"]).and_then(|d| unix_from_iso(&d));
    let mut m = media(id, &jstr(&doc, &["title"]).unwrap_or_else(|| id.into()), "Kika", url, formats);
    m.description = jstr(&doc, &["description"]);
    m.timestamp = ts;
    m.upload_date = ts.map(date_from_unix);
    m.duration = jnum(&doc, &["durationInSeconds"]).or_else(|| jstr(&doc, &["duration"]).and_then(|d| parse_duration(&d)));
    m.subtitles = subtitles;
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert!(matches("https://www.kika.de/logo/videos/logo-vom-dienstag-achtundzwanzig-oktober-zweitausendfuenfundzwanzig-100"));
        assert!(matches("https://www.kika.de/kaltstart/videos/video92498"));
        assert!(matches("https://www.kika.de/die-pfefferkoerner/videos/abgezogen-102"));
        assert!(matches("https://www.kika.de/logo/logo-die-welt-und-ich-562"));
        assert_eq!(captures(VIDEO, "https://www.kika.de/kaltstart/videos/video92498").unwrap()[1].as_deref(), Some("video92498"));
        assert!(captures(VIDEO, "https://www.kika.de/logo/logo-die-welt-und-ich-562").is_none());
        assert!(!matches("https://www.kika.de/logo"));
        assert!(!matches("https://www.kika.de/"));
    }
}
