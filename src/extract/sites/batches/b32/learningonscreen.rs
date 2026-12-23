//! Learning on Screen (BoB, `learningonscreen.ac.uk/ondemand/index.php/prog/<id>`): UK education members only — the
//! session cookie `PHPSESSID-LOS-LIVE` from `--cookies` is required (LOGIN_REQUIRED otherwise). The programme page's
//! `<video>` element(s) carry HLS/DASH sources on `stream.learningonscreen.ac.uk`, which want the site's Origin and
//! Referer. A page with several videos is a playlist of `<page>#dx-item=<n>` entries.

use super::common::{clean_html, element_by_class, html5_element, item_link, re, split_item};
use crate::extract::util::{date_from_unix, parse_duration, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Http, Media, Playlist, Result};
use std::sync::OnceLock;

const ORIGIN: &str = "https://learningonscreen.ac.uk";

fn prog_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://learningonscreen\.ac\.uk/ondemand/index\.php/prog/(\w+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    prog_id(url).is_some()
}

/// `26 Nov 2006 19:00`-like broadcast dates (the yt-dlp test's `unified_timestamp` input).
fn broadcast_ts(s: &str) -> Option<i64> {
    const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"(?i)(\d{1,2})\s+([a-z]{3})[a-z]*\s+(\d{4})(?:[^\d]+(\d{1,2}):(\d{2}))?").captures(s)?;
    let m = MONTHS.iter().position(|x| c[2].eq_ignore_ascii_case(x))? + 1;
    let iso = format!("{}-{:02}-{:02}T{}:{}:00Z", &c[3], m, c[1].parse::<u32>().ok()?, c.get(4).map_or("00", |x| x.as_str()), c.get(5).map_or("00", |x| x.as_str()));
    unix_from_iso(&iso)
}

/// The `<video>` elements of the page, one per media.
fn videos(html: &str) -> Vec<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"(?is)<video\b.*?</video>").find_iter(html).map(|m| m.as_str().to_string()).collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (page, item) = split_item(url);
    let id = prog_id(&page).ok_or_else(|| ExtractError::unsupported(url))?;
    if super::common::cookie(http, ORIGIN, "PHPSESSID-LOS-LIVE").is_none() {
        return Err(ExtractError::login("Learning on Screen: sign in through your institution and pass the session cookies (--cookies)"));
    }
    let (_, html) = http.get_text(&page, &[]).await?;
    static ID_DETAILS: OnceLock<regex::Regex> = OnceLock::new();
    let details = re(&ID_DETAILS, r#"(?is)<[a-z]+[^>]+id=["']programme-details["'][^>]*>(.*)"#).captures(&html).map(|c| c[1].to_string()).unwrap_or_default();
    static H2: OnceLock<regex::Regex> = OnceLock::new();
    static REC: OnceLock<regex::Regex> = OnceLock::new();
    let title = re(&H2, r"(?is)<h2[^>]*>(.*?)</h2>")
        .captures(&details)
        .map(|c| clean_html(&c[1]))
        .filter(|t| !t.is_empty())
        .or_else(|| re(&REC, r#"data-record-title=["']([^"']+)"#).captures(&html).map(|c| clean_html(&c[1])))
        .unwrap_or_else(|| id.clone());
    let ts = element_by_class(&details, "broadcast-date").and_then(|d| broadcast_ts(&clean_html(d.split('<').next().unwrap_or(""))));
    let duration = element_by_class(&details, "prog-running-time").and_then(|d| parse_duration(&clean_html(&d)));
    let mut medias = Vec::new();
    for v in videos(&html) {
        if let Some((mut formats, subtitles, thumb)) = html5_element("https://stream.learningonscreen.ac.uk", &v) {
            if formats.is_empty() {
                continue;
            }
            for f in &mut formats {
                f.http_headers.insert("Origin".into(), ORIGIN.into());
                f.http_headers.insert("Referer".into(), format!("{ORIGIN}/"));
            }
            medias.push((formats, subtitles, thumb));
        }
    }
    if medias.is_empty() {
        return Err(ExtractError::unavailable("Learning on Screen: no video on this page"));
    }
    let n = medias.len();
    if n > 1 && item.is_none() {
        return Ok(Extracted::Playlist(Playlist {
            id: id.clone(),
            title: title.clone(),
            extractor: "LearningOnScreen".into(),
            webpage_url: page.clone(),
            entries: (1..=n).map(|i| Entry { url: item_link(&page, &i.to_string()), id: Some(format!("{id}-{i}")), title: Some(format!("{title} {i}")), ..Default::default() }).collect(),
            ..Default::default()
        }));
    }
    let idx = item.and_then(|i| i.parse::<usize>().ok()).filter(|i| (1..=n).contains(i)).unwrap_or(1);
    let (formats, subtitles, thumb) = medias.swap_remove(idx - 1);
    let (mid, mtitle) = if n > 1 { (format!("{id}-{idx}"), format!("{title} {idx}")) } else { (id, title) };
    Ok(Extracted::Video(Media {
        id: mid,
        title: mtitle,
        extractor: "LearningOnScreen".into(),
        webpage_url: page,
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: if n > 1 { None } else { duration },
        thumbnail: thumb,
        formats,
        subtitles,
        http_headers: [("Origin".to_string(), ORIGIN.to_string()), ("Referer".to_string(), format!("{ORIGIN}/"))].into(),
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_parsing() {
        assert_eq!(prog_id("https://learningonscreen.ac.uk/ondemand/index.php/prog/005D81B2?bcast=22757013").as_deref(), Some("005D81B2"));
        assert!(!matches("https://learningonscreen.ac.uk/ondemand/"));
        assert_eq!(broadcast_ts("Sun 26 Nov 2006, 19:00"), Some(1164567600));
        let html = r#"<video><source src="/a/master.m3u8" type="application/x-mpegURL"></video><p/><video src="/b.mp4"></video>"#;
        assert_eq!(videos(html).len(), 2);
        let (f, _, _) = html5_element("https://stream.learningonscreen.ac.uk", &videos(html)[0]).unwrap();
        assert_eq!(f[0].url, "https://stream.learningonscreen.ac.uk/a/master.m3u8");
    }
}
