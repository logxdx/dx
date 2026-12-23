//! The Epoch Times videos (`theepochtimes.com/<slug>_<id>.html`, and the `theepochtimes.com/epochtv/<slug>-<id>`
//! pages those links now redirect to), as yt-dlp's Epoch extractor: the page's `videobox` names a youmaker.com
//! video whose HLS playlist carries the renditions and subtitles.

use super::common::{media, search};
use crate::extract::util::{host, html_title, meta, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Result};

fn page_id(url: &str) -> Option<String> {
    if host(url) != "theepochtimes.com" {
        return None;
    }
    let p = path_parts(url);
    match p.as_slice() {
        [slug] => search(r"^[\w-]+_(\d+)\.html$", slug),
        [tv, slug] if tv == "epochtv" => search(r"^[\w-]+-(\d+)$", slug),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    page_id(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = page_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page, html) = http.get_text(url, &[]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable(format!("The Epoch Times: no page {id}")),
        _ => e,
    })?;
    let vid = search(r#"<[^>]+\bid=["']videobox["'][^>]*\bdata-id=["']([^"']+)"#, &html)
        .or_else(|| search(r#"<[^>]+\bdata-id=["']([^"']+)["'][^>]*\bid=["']videobox["']"#, &html))
        .ok_or_else(|| ExtractError::unavailable("The Epoch Times: no video on this page"))?;
    let hls = format!("http://vs1.youmaker.com/assets/{vid}/playlist.m3u8");
    let title = html_title(&html)
        .or_else(|| meta(&html, &["og:title"]))
        .map(|t| t.trim_end_matches(" | EpochTV").trim_end_matches(" | The Epoch Times").to_string())
        .unwrap_or_else(|| vid.clone());
    let mut m = media("Epoch", &vid, &title, &page);
    m.thumbnail = meta(&html, &["og:image"]);
    m.description = meta(&html, &["og:description", "description"]);
    m.subtitles = crate::extract::hls::subtitles(http, &hls, &[]).await;
    m.formats = vec![Format::hls("hls", &hls)];
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids() {
        assert_eq!(
            page_id("https://www.theepochtimes.com/they-can-do-audio-video-physical-surveillance-on-you-24h-365d-a-year-rex-lee-on-intrusive-apps_4661688.html").as_deref(),
            Some("4661688")
        );
        assert_eq!(page_id("https://www.theepochtimes.com/epochtv/they-can-do-audio-video-4661688").as_deref(), Some("4661688"));
        assert_eq!(page_id("https://www.theepochtimes.com/us/some-news-5512345"), None);
        assert_eq!(page_id("https://www.theepochtimes.com/"), None);
    }
}
