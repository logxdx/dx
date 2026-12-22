//! YouJizz (`youjizz.com/videos/<slug>-<id>.html`, `/videos/embed/<id>`), as yt-dlp's YouJizz extractor: the page's
//! `dataEncodings`/`encodings` list holds the MP4 and HLS files, else its HTML5 `<source>`s do.

use super::common::{fetch, height_of, media, rx, search, unescape};
use crate::extract::util::{abs_url, html_title, parse_duration, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Result};
use serde_json::Value;

fn video_id(url: &str) -> Option<String> {
    let c = rx(r"^https?://(?:\w+\.)?youjizz\.com/videos/(?:[^/#?]*-(\d+)\.html|embed/(\d+))").captures(url)?;
    c.get(1).or(c.get(2)).map(|m| m.as_str().to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    // Plain http is answered with a national block page on some networks; the site serves https.
    let (final_url, page) = fetch(http, "YouJizz", &url.replacen("http://", "https://", 1), &[]).await?;
    let title = html_title(&page).map(|t| unescape(&t)).ok_or_else(|| ExtractError::parse("YouJizz: no title"))?;
    let mut formats = Vec::new();
    let encodings: Value = search(&page, &[r"(?s)[Ee]ncodings\s*=\s*(\[.+?\]);\n"])
        .and_then(|j| serde_json::from_str(&j).ok())
        .unwrap_or(Value::Null);
    for e in encodings.as_array().into_iter().flatten() {
        let Some(u) = e["filename"].as_str().filter(|u| u.starts_with("http") || u.starts_with("//")).map(abs_url) else { continue };
        if url_ext(&u).as_deref() == Some("m3u8") {
            // The "Auto" set only repeats the per-quality playlists.
            if !u.contains(".urlset/") {
                let name = e["name"].as_str().unwrap_or("");
                let mut f = Format::hls(&format!("hls-{name}").trim_end_matches('-').to_string(), &u);
                f.height = height_of(name);
                formats.push(f);
            }
            continue;
        }
        let fid = e["name"].as_str().or(e["quality"].as_str()).unwrap_or("mp4").to_string();
        let mut f = Format::http(&fid, &u, "mp4");
        f.height = height_of(&fid);
        formats.push(f);
    }
    if formats.is_empty() {
        for c in rx(r#"<source[^>]+src=["']([^"']+)["'][^>]*>"#).captures_iter(&page) {
            let u = abs_url(&unescape(&c[1]));
            if !formats.iter().any(|f: &Format| f.url == u) {
                formats.push(Format::http(&format!("html5-{}", formats.len()), &u, &url_ext(&u).unwrap_or_else(|| "mp4".into())));
            }
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("YouJizz: the page has no video files"));
    }
    let mut m = media("youjizz", &id, title.trim(), &final_url);
    m.duration = search(&page, &[r"<strong>Runtime:</strong>([^<]+)"]).and_then(|d| parse_duration(d.trim()));
    m.uploader = search(&page, &[r"(?s)<strong>Uploaded By:.*?<a[^>]*>([^<]+)"]).map(|u| unescape(u.trim()));
    m.formats = formats;
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(video_id("http://www.youjizz.com/videos/zeichentrick-1-2189178.html").as_deref(), Some("2189178"));
        assert_eq!(video_id("http://www.youjizz.com/videos/-2189178.html").as_deref(), Some("2189178"));
        assert_eq!(video_id("https://www.youjizz.com/videos/embed/31991001").as_deref(), Some("31991001"));
        assert!(!matches("https://www.youjizz.com/search/foo.html"));
    }
}
