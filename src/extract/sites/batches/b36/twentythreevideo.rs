//! TwentyThree (23video) player links (`<site>.twentythree.net|23video.com|filmweb.no/v.ihtml/player.html?...photo_id=`):
//! the site's `api/photo/list` (JSON wrapped in `var visual = ...`) gives each rendition's download path, size and
//! dimensions (mobile, medium, HD, 1080p, 4K, plus an MP3 of the sound) and the thumbnails.

use super::common::re;
use crate::extract::util::{date_from_unix, jnum, jstr, origin};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};
use serde_json::Value;
use std::sync::OnceLock;

fn parse_url(url: &str) -> Option<(String, String, String)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(
        &RE,
        r"^https?://([^./]+\.(?:twentythree\.net|23video\.com|filmweb\.no))/v\.ihtml/player\.html\?(.*?\bphoto(?:_|%5[fF])id=(\d+).*)",
    )
    .captures(url)?;
    Some((c[1].to_string(), c[2].split('#').next().unwrap_or("").to_string(), c[3].to_string()))
}

pub fn matches(url: &str) -> bool {
    parse_url(url).is_some()
}

fn num(p: &Value, key: &str) -> Option<u64> {
    jnum(p, &[key]).filter(|n| *n > 0.0).map(|n| n as u64)
}

fn media(p: &Value, id: &str, base: &str, url: &str) -> Result<Media> {
    let mut formats = Vec::new();
    if let Some(a) = jstr(p, &["audio_download"]) {
        let mut f = Format::http("audio", &format!("{base}{a}"), "mp3").audio_only("mp3");
        f.filesize = num(p, "audio_size");
        formats.push(f);
    }
    for q in ["mobile_high", "medium", "hd", "1080p", "4k"] {
        let k = format!("video_{q}_");
        let Some(path) = jstr(p, &[&format!("{k}download")]) else { continue };
        let mut f = Format::http(q, &format!("{base}{path}"), "mp4");
        f.width = num(p, &format!("{k}width")).map(|w| w as u32);
        f.height = num(p, &format!("{k}height")).map(|h| h as u32);
        f.filesize = num(p, &format!("{k}size"));
        formats.push(f);
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("TwentyThree: no downloadable rendition"));
    }
    let thumbnails: Vec<Thumbnail> = ["quad16", "quad50", "quad75", "quad100", "small", "portrait", "standard", "medium", "large", "original"]
        .iter()
        .filter_map(|t| {
            Some(Thumbnail {
                url: format!("{base}{}", jstr(p, &[&format!("{t}_download")])?),
                width: num(p, &format!("{t}_width")).map(|w| w as u32),
                height: num(p, &format!("{t}_height")).map(|h| h as u32),
            })
        })
        .collect();
    let ts = num(p, "creation_date_epoch").map(|t| t as i64);
    Ok(Media {
        id: id.to_string(),
        title: jstr(p, &["title"]).unwrap_or_else(|| id.to_string()),
        extractor: "23video".into(),
        webpage_url: url.to_string(),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jnum(p, &["video_length_float"]).or_else(|| jnum(p, &["video_length"])).filter(|d| *d > 0.0),
        view_count: num(p, "view_count"),
        uploader_id: jstr(p, &["user_id"]),
        uploader: jstr(p, &["display_name"]),
        thumbnail: thumbnails.last().map(|t| t.url.clone()),
        thumbnails,
        formats,
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (domain, query, id) = parse_url(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (final_url, body) = http.get_text(&format!("https://{domain}/api/photo/list?{query}&format=json"), &[]).await?;
    // The account may live on another domain now (twentythree.net -> twentythree.com): its files are there too.
    let base = origin(&final_url).unwrap_or_else(|| format!("https://{domain}"));
    let start = body.find('{').ok_or_else(|| ExtractError::parse("TwentyThree: no photo data"))?;
    let end = body.rfind('}').ok_or_else(|| ExtractError::parse("TwentyThree: no photo data"))?;
    let v: Value = serde_json::from_str(&body[start..=end]).map_err(|_| ExtractError::parse("TwentyThree: photo data is not JSON"))?;
    let p = if v["photo"].is_object() { &v["photo"] } else { &v["photos"][0] };
    if !p.is_object() {
        return Err(ExtractError::unavailable("TwentyThree: video not found (or private)"));
    }
    Ok(Extracted::Video(media(p, &id, &base, url)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_photo() {
        let (d, q, id) = parse_url("https://video.twentythree.net/v.ihtml/player.html?showDescriptions=0&source=site&photo%5fid=20448876&autoPlay=1").unwrap();
        assert_eq!((d.as_str(), id.as_str()), ("video.twentythree.net", "20448876"));
        assert!(q.ends_with("autoPlay=1"));
        assert!(matches("https://bonnier-publications-danmark.23video.com/v.ihtml/player.html?token=f0dc&source=embed&photo%5fid=36137620"));
        assert!(!matches("https://video.twentythree.net/video/20448876/x"));
        let p = serde_json::json!({"title":"T","creation_date_epoch":"1513855354","video_length":"146","user_id":"12258964","display_name":"R",
            "video_hd_download":"/1/2/hd.mp4","video_hd_width":"1280","video_hd_height":"720","video_hd_size":"21789516",
            "video_4k_download":"","video_4k_size":"0","audio_download":"/1/a.mp3","audio_size":"878452","large_download":"/l.jpg"});
        let m = media(&p, "1", "https://video.twentythree.com", "u").unwrap();
        assert_eq!(m.formats.len(), 2);
        assert_eq!(m.formats[1].url, "https://video.twentythree.com/1/2/hd.mp4");
        assert_eq!((m.formats[1].height, m.formats[1].filesize), (Some(720), Some(21789516)));
        assert_eq!(m.upload_date.as_deref(), Some("20171221"));
    }
}
