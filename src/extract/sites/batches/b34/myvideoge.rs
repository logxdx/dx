//! MyVideo.ge (`myvideo.ge/v/<id>`): the page's JW Player setup lists the SD/HD sources; title, description,
//! uploader and the upload date (Georgian month names) come from the page.

use super::common::{clean_html, element_by_class, js_to_json, media, search};
use crate::extract::util::{html_title, html_unescape, jstr, meta, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Result};
use serde_json::Value;

const MONTHS_KA: [&str; 12] = ["იანვარი", "თებერვალი", "მარტი", "აპრილი", "მაისი", "ივნისი", "ივლისი", "აგვისტო", "სექტემბერი", "ოქტომბერი", "ნოემბერი", "დეკემბერი"];

fn video_id(url: &str) -> Option<String> {
    search(url, &[r"^https?://(?:www\.)?myvideo\.ge/v/([0-9]+)"])
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// The `sources: [...]` of `jwplayer('mvplayer').setup({...})`.
fn jw_sources(page: &str) -> Vec<Value> {
    search(page, &[r#"(?s)jwplayer\s*\(\s*['"]mvplayer['"]\s*\)\s*\.\s*setup\s*\(.*?\bsources\s*:\s*(\[.*?])\s*[,});]"#])
        .and_then(|s| serde_json::from_str::<Value>(&js_to_json(&s)).ok())
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
}

fn formats(sources: &[Value]) -> Vec<Format> {
    let mut out = Vec::new();
    for s in sources {
        let Some(file) = jstr(s, &["file"]).or_else(|| jstr(s, &["src"])) else { continue };
        let label = jstr(s, &["label"]).unwrap_or_default();
        let ty = jstr(s, &["type"]).unwrap_or_default();
        let mut f = if ty.contains("mpegurl") || ty == "hls" || file.contains(".m3u8") {
            Format::hls("hls", &file)
        } else {
            let ext = url_ext(&file).filter(|e| e.len() <= 4).unwrap_or_else(|| "mp4".into());
            Format::http(if label.is_empty() { &ext } else { &label }, &file, &ext)
        };
        // As yt-dlp's qualities(('SD', 'HD')).
        f.preference = match label.as_str() {
            "HD" => Some(1),
            "SD" => Some(0),
            _ => None,
        };
        f.height = jstr(s, &["height"]).and_then(|h| h.parse().ok()).or_else(|| search(&label, &[r"(\d{3,4})p"]).and_then(|h| h.parse().ok()));
        out.push(f);
    }
    out
}

/// `11 ივნისი 2020` (or an English date) as `YYYYMMDD`.
fn upload_date(s: &str) -> Option<String> {
    const EN: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
    let mut t = clean_html(s);
    for (i, ka) in MONTHS_KA.iter().enumerate() {
        t = t.replace(ka, EN[i]);
    }
    super::common::unified_strdate(t.trim())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http.get_text(url, &[]).await?;
    let formats = formats(&jw_sources(&page));
    if formats.is_empty() {
        return Err(ExtractError::unavailable("MyVideo.ge: no video on the page"));
    }
    let title = meta(&page, &["og:title"])
        .or_else(|| element_by_class(&page, "my_video_title").map(|t| clean_html(&t)).filter(|t| !t.is_empty()))
        .or_else(|| html_title(&page))
        .unwrap_or_else(|| id.clone());
    let mut m = media("MyVideoGe", &id, &title, url);
    m.formats = formats;
    m.description = meta(&page, &["og:description"])
        .or_else(|| search(&page, &[r#"(?s)<[^>]+\bid="long_desc_holder"[^>]*>(.*?)</"#]).map(|d| clean_html(&d)))
        .or_else(|| meta(&page, &["description"]));
    m.uploader = search(&page, &[r#"<a[^>]+class="mv_user_name"[^>]*>([^<]+)<"#]).map(|u| html_unescape(u.trim()));
    m.upload_date = element_by_class(&page, "mv_vid_upl_date").and_then(|d| upload_date(&d));
    m.thumbnail = meta(&page, &["og:image"]);
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_sources() {
        assert_eq!(video_id("https://www.myvideo.ge/v/3941048").as_deref(), Some("3941048"));
        assert!(video_id("https://www.myvideo.ge/c/x").is_none());
        let p = r#"jwplayer('mvplayer').setup({ width: '100%', sources: [{file: 'https://a/sd.mp4', label: 'SD'}, {file: 'https://a/hd.mp4', label: 'HD'}], image: 'x' });"#;
        let f = formats(&jw_sources(p));
        assert_eq!(f.len(), 2);
        assert_eq!(f[1].format_id, "HD");
        assert_eq!(f[1].preference, Some(1));
        assert_eq!(upload_date("11 ივნისი 2020").as_deref(), Some("20200611"));
    }
}
