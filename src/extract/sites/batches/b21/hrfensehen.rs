//! hr-fernsehen / hessenschau (Hessischer Rundfunk): a video page (`hessenschau.de/...,video-<6 digits>.html`,
//! `hr-fernsehen.de/...,video-<n>.html`) and its media player loader (HLS and progressive MP4s, subtitles).

use super::common::{loose_ts, search};
use crate::extract::util::{date_from_unix, html_unescape, jnum, jstr, meta};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle};
use serde_json::Value;

fn video_id(url: &str) -> Option<String> {
    crate::extract::util::regex_cached(r"^https?://www\.(?:hr-fernsehen|hessenschau)\.de/.*,video-([0-9]{6})\.html").ok()?.captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn formats(loader: &Value) -> Vec<Format> {
    let quality = crate::extract::util::regex_cached(r"([0-9]{3,4})x([0-9]{3,4})-([0-9]{2})p-([0-9]{3,4})kbit").unwrap();
    let mut out = Vec::new();
    for m in loader["mediaCollection"]["streams"][0]["media"].as_array().into_iter().flatten() {
        let Some(u) = jstr(m, &["url"]) else { continue };
        if jstr(m, &["mimeType"]).is_some_and(|t| t.contains("mpegurl")) || u.contains(".m3u8") {
            out.push(Format::hls("hls", &u));
            continue;
        }
        let h = jnum(m, &["maxHResolutionPx"]).map(|n| n as u32);
        let mut f = Format::http(&h.map(|h| format!("{h}p")).unwrap_or_else(|| "http".into()), &u, "mp4");
        f.height = h;
        if let Some(c) = quality.captures(&u) {
            f.width = c[1].parse().ok();
            f.height = c[2].parse().ok();
            f.fps = c[3].parse().ok();
            f.tbr = c[4].parse().ok();
        }
        out.push(f);
    }
    super::common::unique_ids(&mut out);
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http.get_text(url, &[]).await?;
    let raw = search(&page, &[r"data-(?:new-)?hr-mediaplayer-loader='([^']*)'"]).ok_or_else(|| ExtractError::unavailable("hessenschau: no video on this page"))?;
    let loader: Value = serde_json::from_str(&html_unescape(&raw)).map_err(|_| ExtractError::parse("hessenschau: bad player data"))?;
    let formats = formats(&loader);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("hessenschau: no streams for this video"));
    }
    let mut m = Media {
        id: id.clone(),
        title: meta(&page, &["og:title", "twitter:title", "name"]).unwrap_or(id),
        extractor: "hrfernsehen".into(),
        webpage_url: url.into(),
        description: meta(&page, &["description"]),
        timestamp: search(&page, &[r#"<time\sdatetime="(\d{4}\W\d{1,2}\W\d{1,2})"#]).and_then(|d| loose_ts(&d)),
        duration: jnum(&loader, &["playerConfig", "pluginData", "trackingAti@all", "richMedia", "duration"]),
        thumbnail: search(&page, &[r#"thumbnailUrl\W*([^"]+)"#]),
        formats,
        ..Default::default()
    };
    m.upload_date = m.timestamp.map(date_from_unix);
    if let Some(s) = jstr(&loader, &["mediaCollection", "subTitles", "0", "sources", "0", "url"]) {
        let ext = crate::extract::util::url_ext(&s).unwrap_or_else(|| "vtt".into());
        m.subtitles.insert("de".into(), vec![Subtitle { url: s, ext, name: None }]);
    }
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_formats() {
        assert_eq!(video_id("https://www.hessenschau.de/tv-sendung/hessenschau-vom-26082020,video-130546.html").as_deref(), Some("130546"));
        assert!(matches("https://www.hr-fernsehen.de/sendungen-a-z/mex/sendungen/fair-und-gut,video-130544.html"));
        assert!(!matches("https://www.hessenschau.de/tv-sendung/index.html"));
        let l = serde_json::json!({"mediaCollection": {"streams": [{"media": [
            {"url": "https://a/master.m3u8", "mimeType": "application/vnd.apple.mpegurl"},
            {"url": "https://a/x_480x270-25p-250kbit.mp4", "maxHResolutionPx": 480}]}]}});
        let f = formats(&l);
        assert_eq!(f.len(), 2);
        assert_eq!(f[1].format_id, "480p");
        assert_eq!(f[1].height, Some(270));
        assert_eq!(f[1].tbr, Some(250.0));
    }
}
