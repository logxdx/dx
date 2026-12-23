//! JOJ (Slovak TV): the embed player (`media.joj.sk/embed/<id>`); its page lists the MP4 renditions (`bitrates`/`src`)
//! or, for old clips, the `Video.php` playlist names the files. media.joj.sk sits behind a Cloudflare check that
//! answers BLOCKED to clients that don't run its script.

use super::common::{captures, media, og_title, search};
use crate::extract::util::{html_title, json_after_re, jstr};
use crate::extract::{ExtractError, Extracted, Format, Http, Result};

const VALID: &str = r"^https?://media\.joj\.sk/embed/([^/?#^]+)";

pub fn matches(url: &str) -> bool {
    captures(VALID, url).is_some()
}

fn height_of(s: &str) -> Option<u32> {
    let c = crate::extract::util::regex_cached(r"(\d+)[pP]|(pal)\.").ok()?.captures(s)?;
    if c.get(2).is_some() {
        return Some(576);
    }
    c.get(1)?.as_str().parse().ok()
}

/// The MP4 links of the page's `bitrates = {...}` (or `src = {...}`), a JS object with single quotes.
fn page_formats(html: &str) -> Vec<Format> {
    let Some(raw) = search(html, &[r"(?s)(?:src|bitrates)\s*=\s*(\{.+?\});"]) else { return Vec::new() };
    let json = raw.replace('\'', "\"");
    let json = crate::extract::util::regex_cached(r#"([{,]\s*)([A-Za-z_]\w*)\s*:"#).unwrap().replace_all(&json, "$1\"$2\":").into_owned();
    let v: serde_json::Value = serde_json::from_str(&json).unwrap_or_default();
    v["mp4"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|u| u.as_str())
        .map(|u| {
            let h = height_of(u);
            let mut f = Format::http(&h.map(|h| format!("{h}p")).unwrap_or_else(|| "mp4".into()), u, "mp4");
            f.height = h;
            f
        })
        .collect()
}

/// The files of the old `Video.php` playlist (`<file path=... id=... label=...>`).
fn playlist_formats(xml: &str) -> Vec<Format> {
    let tag = crate::extract::util::regex_cached(r"<file\b([^>]*)>").unwrap();
    let attr = |t: &str, n: &str| search(t, &[&format!(r#"\b{n}="([^"]*)""#)]);
    tag.captures_iter(xml)
        .filter_map(|c| {
            let t = &c[1];
            let path = attr(t, "path")?;
            let id = attr(t, "id").or_else(|| attr(t, "label"));
            let mut f = Format::http(id.as_deref().unwrap_or("mp4"), &format!("http://n16.joj.sk/storage/{}", path.replacen("dat/", "", 1)), "mp4");
            f.height = height_of(id.as_deref().unwrap_or(&path));
            Some(f)
        })
        .collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = captures(VALID, url).and_then(|c| c[1].clone()).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(&format!("https://media.joj.sk/embed/{id}"), &[]).await?;
    if html.contains("<title>Just a moment...</title>") {
        return Err(ExtractError::blocked("media.joj.sk"));
    }
    let title = json_after_re(&html, &crate::extract::util::regex_cached(r"videoTitle\s*:").unwrap())
        .and_then(|v| jstr(&v, &[]))
        .or_else(|| search(&html, &[r#"videoTitle\s*:\s*["']([^"']+)["']"#]))
        .or_else(|| html_title(&html))
        .or_else(|| og_title(&html))
        .unwrap_or_else(|| id.clone());
    let mut formats = page_formats(&html);
    if formats.is_empty() {
        let (_, xml) = http.get_text(&format!("https://media.joj.sk/services/Video.php?clip={id}"), &[]).await?;
        formats = playlist_formats(&xml);
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("JOJ: this video has no files"));
    }
    let mut m = media(&id, &title, "Joj", url, formats);
    m.duration = search(&html, &[r"videoDuration\s*:\s*(\d+)"]).and_then(|d| d.parse().ok());
    m.thumbnail = crate::extract::util::meta(&html, &["og:image"]);
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_formats() {
        assert_eq!(captures(VALID, "https://media.joj.sk/embed/a388ec4c-6019-4a4a-9312-b1bee194e932").unwrap()[1].as_deref(), Some("a388ec4c-6019-4a4a-9312-b1bee194e932"));
        assert!(matches("https://media.joj.sk/embed/9i1cxv"));
        assert!(!matches("https://www.joj.sk/"));
        let html = "var bitrates = {'mp4': ['https://x/a-540p.mp4', 'https://x/a.pal.mp4']};";
        let f = page_formats(html);
        assert_eq!((f.len(), f[0].height, f[1].height), (2, Some(540), Some(576)));
        let xml = r#"<playlist><files><file id="720p" path="dat/a/b.mp4"/></files></playlist>"#;
        assert_eq!(playlist_formats(xml)[0].url, "http://n16.joj.sk/storage/a/b.mp4");
    }
}
