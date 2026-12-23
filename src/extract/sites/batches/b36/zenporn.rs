//! ZenPorn (`zenporn.com/video/<id>`): the page embeds a player from a partner tube (`<host>/embed/<id>/`), whose
//! `api/videofile.php` answers the file path in base64 written with look-alike Cyrillic letters (`А В С Е М` for
//! `A B C E M`, `.` `,` `~` for `+` `/` `=`), and whose `api/json/video/...` document carries title, uploader and date.

use super::common::{re, search};
use crate::extract::util::{base64_decode, date_from_iso, host, jstr};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;
use std::sync::OnceLock;

fn video_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?zenporn\.com/video/(\d+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// The info document's link: `<id>` filed under its millions and thousands (`/2000000/2297000/2297875.json`).
fn info_url(domain: &str, id: u64, lifetime: u64) -> String {
    let parts: Vec<String> = [1_000_000u64, 1_000, 1].iter().map(|i| (id / i * i).to_string()).collect();
    format!("https://{domain}/api/json/video/{lifetime}/{}.json", parts.join("/"))
}

/// The player's obfuscated base64 file path, decoded.
fn decode_video_url(encoded: &str) -> Option<String> {
    let std: String = encoded
        .chars()
        .map(|c| match c {
            'А' => 'A',
            'В' => 'B',
            'С' => 'C',
            'Е' => 'E',
            'М' => 'M',
            '.' => '+',
            ',' => '/',
            '~' => '=',
            c => c,
        })
        .collect();
    if !std.chars().all(|c| c.is_ascii_alphanumeric() || "+/=".contains(c)) {
        return None;
    }
    String::from_utf8(base64_decode(&std)?).ok()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page, html) = http.get_text(url, &[]).await?;
    let embed = regex::Regex::new(r"https://([\w.-]+\.\w{3})/embed/(\d+)/")
        .ok()
        .and_then(|r| r.captures(&html))
        .ok_or_else(|| ExtractError::unavailable("ZenPorn: no player on this page"))?;
    let (domain, id) = (embed[1].to_string(), embed[2].to_string());
    // The partner tubes move to other domains: the file path belongs to the host the API finally answers from.
    let (final_api, body) = http
        .get_text(&format!("https://{domain}/api/videofile.php?video_id={id}&lifetime=8640000"), &[("Referer", &page)])
        .await?;
    let files: Value = serde_json::from_str(&body).map_err(|_| ExtractError::parse("ZenPorn: the video file answer is not JSON"))?;
    let encoded = jstr(&files, &["0", "video_url"]).ok_or_else(|| ExtractError::unavailable("ZenPorn: no video file"))?;
    let path = decode_video_url(&encoded).ok_or_else(|| ExtractError::parse("ZenPorn: unable to decode the video link"))?;
    let file_host = Some(host(&final_api)).filter(|h| !h.is_empty()).unwrap_or(domain.clone());
    let file_url = if path.starts_with("http") { path } else { format!("https://{file_host}{path}") };
    let ext = jstr(&files, &["0", "format"]).map(|f| f.trim_start_matches('.').to_string()).unwrap_or_else(|| "mp4".into());
    let info = match id.parse::<u64>() {
        Ok(n) => http.get_json(&info_url(&domain, n, 86400), &[]).await.ok(),
        Err(_) => None,
    };
    let v = info.as_ref().map(|i| &i["video"]).cloned().unwrap_or_default();
    Ok(Extracted::Video(Media {
        title: jstr(&v, &["title"])
            .or_else(|| search(&html, &[r"<title>([^<]+)</title>"]).map(|t| crate::extract::util::html_unescape(t.trim())))
            .unwrap_or_else(|| id.clone()),
        id,
        extractor: "zenporn".into(),
        webpage_url: page.clone(),
        description: jstr(&v, &["description"]),
        thumbnail: jstr(&v, &["thumb"]),
        upload_date: jstr(&v, &["post_date"]).and_then(|d| date_from_iso(&d)),
        uploader: jstr(&v, &["user", "username"]),
        age_limit: Some(18),
        // The CDN accepts no Referer or the partner tube's own one (`referer=none,.manysex.com` in its links).
        formats: vec![Format::http(&ext, &file_url, &ext).header("Referer", &format!("https://{file_host}/"))],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_decoding() {
        assert_eq!(video_id("https://zenporn.com/video/15627016/desi-bhabi-ki-chudai").as_deref(), Some("15627016"));
        assert!(!matches("https://zenporn.com/categories/"));
        assert_eq!(info_url("x.com", 2297875, 86400), "https://x.com/api/json/video/86400/2000000/2297000/2297875.json");
        // "/get_file/" in base64 with the look-alike letters.
        assert_eq!(decode_video_url("L2dldF9maWxlLw~~").as_deref(), Some("/get_file/"));
        // Cyrillic Е (U+0415) stands for E.
        assert_eq!(decode_video_url("L2dldF9maWxlLz\u{415}v").as_deref(), Some("/get_file/1/"));
        assert!(decode_video_url("not base64!").is_none());
    }
}
