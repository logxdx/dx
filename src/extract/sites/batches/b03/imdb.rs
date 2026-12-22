//! IMDb trailers and clips (`imdb.com/video/vi<id>`, `/title/tt.../videoplayer/vi<id>`, `#lb-vi<id>` links): the
//! playback URLs in the video page's Next.js data (or the legacy playback-data API); and IMDb lists of videos.

use super::common::next_data;
use crate::extract::util::{html_title, jstr, ju64, meta, url_ext};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use regex::Regex;
use serde_json::{json, Value};

#[derive(Debug, PartialEq)]
enum Kind {
    Video(String),
    List(String),
}

fn kind(url: &str) -> Option<Kind> {
    static RES: std::sync::OnceLock<(Regex, Regex)> = std::sync::OnceLock::new();
    let (video, list) = RES.get_or_init(|| {
        (
            Regex::new(r"^https?://(?:www|m)\.imdb\.com/(?:video|title|list|videoplayer).*?[/-]vi(\d+)").unwrap(),
            Regex::new(r"^https?://(?:www\.)?imdb\.com/list/ls(\d{9})(?:[/?#]|$)").unwrap(),
        )
    });
    if let Some(c) = video.captures(url) {
        return Some(Kind::Video(c[1].to_string()));
    }
    list.captures(url).map(|c| Kind::List(c[1].to_string()))
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn b64(s: &str) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let b = s.as_bytes();
    let mut out = String::new();
    for ch in b.chunks(3) {
        let n = (ch[0] as u32) << 16 | (*ch.get(1).unwrap_or(&0) as u32) << 8 | *ch.get(2).unwrap_or(&0) as u32;
        for k in 0..4 {
            out.push(if k <= ch.len() { A[(n >> (18 - 6 * k) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

/// IMDb's AWS WAF answers bots with an empty 202 page carrying a JavaScript challenge.
fn waf_check(page: &str) -> Result<()> {
    if page.trim().is_empty() || page.contains("awsWafCookieDomainList") || page.contains("challenge-container") {
        return Err(ExtractError::blocked("imdb.com"));
    }
    Ok(())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Video(id) => video(http, &id).await,
        Kind::List(id) => list(http, url, &id).await,
    }
}

async fn video(http: &Http, id: &str) -> Result<Extracted> {
    let page_url = format!("https://www.imdb.com/video/vi{id}");
    let (_, page) = http.get_text(&page_url, &[]).await?;
    waf_check(&page)?;
    let nd = next_data(&page).unwrap_or_default();
    let vi = &nd["props"]["pageProps"]["videoPlaybackData"]["video"];
    let title = jstr(vi, &["name", "value"])
        .or_else(|| jstr(vi, &["primaryTitle", "titleText", "text"]))
        .or_else(|| meta(&page, &["og:title", "twitter:title"]))
        .or_else(|| html_title(&page))
        .unwrap_or_else(|| format!("vi{id}"));
    let mut data: Vec<Value> = vi["playbackURLs"].as_array().cloned().unwrap_or_default();
    if data.is_empty() {
        let key = b64(&json!({"type": "VIDEO_PLAYER", "subType": "FORCE_LEGACY", "id": format!("vi{id}")}).to_string());
        if let Ok(v) = http.get_json(&format!("https://www.imdb.com/ve/data/VIDEO_PLAYBACK_DATA?key={}", crate::extract::util::enc(&key)), &[]).await {
            data = v[0]["videoLegacyEncodings"].as_array().cloned().unwrap_or_default();
        }
    }
    let quality = ["SD", "480p", "720p", "1080p"];
    let mut formats = Vec::new();
    for e in &data {
        let Some(u) = jstr(e, &["url"]).filter(|u| u.starts_with("http")) else { continue };
        let mime = jstr(e, &["videoMimeType"]).or_else(|| jstr(e, &["mimeType"])).unwrap_or_default().to_lowercase();
        if mime.contains("mpegurl") || mime == "m3u8" || url_ext(&u).as_deref() == Some("m3u8") {
            let mut f = Format::hls("hls", &u);
            f.preference = Some(1);
            formats.push(f);
            continue;
        }
        let fid = jstr(e, &["displayName", "value"]).or_else(|| jstr(e, &["videoDefinition"])).or_else(|| jstr(e, &["definition"])).unwrap_or_else(|| "mp4".into());
        let mut f = Format::http(&fid, &u, url_ext(&u).filter(|x| x == "mp4" || x == "webm").as_deref().unwrap_or("mp4"));
        f.preference = quality.iter().position(|q| *q == fid).map(|p| p as i32 - 10);
        f.height = fid.trim_end_matches('p').parse().ok();
        formats.push(f);
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable(format!("IMDb: video vi{id} has no playable stream")));
    }
    Ok(Extracted::Video(Media {
        id: id.into(),
        title,
        extractor: "imdb".into(),
        webpage_url: page_url,
        description: jstr(vi, &["description", "value"]),
        thumbnail: jstr(vi, &["thumbnail", "url"]),
        duration: ju64(vi, &["runtime", "value"]).map(|d| d as f64),
        playlist: jstr(vi, &["primaryTitle", "titleText", "text"]),
        formats,
        ..Default::default()
    }))
}

async fn list(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let (_, page) = http.get_text(url, &[]).await?;
    waf_check(&page)?;
    let re = Regex::new(r#"href="(/(?:list/ls\d+/videoplayer|video(?:/[^/"]+)?)/vi(\d+)[^"]*)""#).unwrap();
    let mut seen = std::collections::HashSet::new();
    let entries: Vec<Entry> = re
        .captures_iter(&page)
        .filter(|c| seen.insert(c[2].to_string()))
        .map(|c| Entry { url: format!("https://www.imdb.com/video/vi{}", &c[2]), id: Some(c[2].to_string()), ..Default::default() })
        .collect();
    if entries.is_empty() {
        return Err(ExtractError::unavailable(format!("IMDb: list ls{id} has no videos")));
    }
    let title = meta(&page, &["og:title"])
        .or_else(|| Regex::new(r#"(?s)<h1[^>]*>(.*?)</h1>"#).unwrap().captures(&page).map(|c| super::common::clean_html(&c[1])))
        .unwrap_or_else(|| format!("ls{id}"));
    Ok(Extracted::Playlist(Playlist { id: id.into(), title, extractor: "imdb:list".into(), webpage_url: url.into(), uploader: None, entries }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds() {
        for (u, id) in [
            ("http://www.imdb.com/video/imdb/vi2524815897", "2524815897"),
            ("https://www.imdb.com/video/vi3516832537", "3516832537"),
            ("http://www.imdb.com/video/_/vi2524815897", "2524815897"),
            ("http://www.imdb.com/title/tt1667889/?ref_=ext_shr_eml_vi#lb-vi2524815897", "2524815897"),
            ("http://www.imdb.com/title/tt1667889/#lb-vi2524815897", "2524815897"),
            ("http://www.imdb.com/videoplayer/vi1562949145", "1562949145"),
            ("http://www.imdb.com/title/tt4218696/videoplayer/vi2608641561", "2608641561"),
            ("https://www.imdb.com/list/ls009921623/videoplayer/vi260482329", "260482329"),
        ] {
            assert_eq!(kind(u), Some(Kind::Video(id.into())), "{u}");
        }
        assert_eq!(kind("https://www.imdb.com/list/ls009921623/"), Some(Kind::List("009921623".into())));
        assert_eq!(kind("https://www.imdb.com/title/tt1667889/"), None);
    }

    #[test]
    fn key() {
        let back = crate::extract::util::base64_decode(&b64(r#"{"id":"vi1"}"#)).unwrap();
        assert_eq!(back, br#"{"id":"vi1"}"#);
        assert_eq!(b64("ab"), "YWI=");
    }
}
