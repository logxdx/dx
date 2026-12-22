//! RedTube (`redtube.com/<id>`, the language subdomains, `redtube.com.br`, `embed.redtube.com/?id=<id>`; the site
//! moves visitors to `redtube.net`), as yt-dlp's RedTube extractor: the page's `mediaDefinition` points at JSON
//! lists of the HLS and MP4 files.

use super::common::{aylo_formats, fetch_age, ld_video, media, merge_ld, rx, search, search_clean, str_to_int, unescape};
use crate::extract::util::{json_after_re, meta};
use crate::extract::{ExtractError, Extracted, Format, Http, Result};

fn video_id(url: &str) -> Option<String> {
    rx(r"^https?://(?:(?:\w+\.)?redtube\.(?:com(?:\.br)?|net)/|embed\.redtube\.com/\?.*?\bid=)([0-9]+)")
        .captures(url)
        .map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (final_url, page) = fetch_age(http, "RedTube", &format!("https://www.redtube.com/{id}"), "age_verified=1", &[]).await?;
    for (pats, msg) in [
        (&["video-deleted-info", ">This video has been removed"][..], "has been removed"),
        (&["private_video_text", ">This video is private", ">Send a friend request to its owner to be able to view it"][..], "is private"),
    ] {
        if pats.iter().any(|p| page.contains(p)) {
            return Err(ExtractError::unavailable(format!("RedTube: video {id} {msg}")));
        }
    }
    let ld = ld_video(&page);
    let title = ld
        .as_ref()
        .and_then(|l| l["name"].as_str().map(unescape))
        .or_else(|| {
            search_clean(
                &page,
                &[
                    r#"(?s)<h\d[^>]+class="(?:video_title_text|videoTitle|video_title|video_page_title)[^"]*"[^>]*>(.+?)</h\d>"#,
                    r#"(?:videoTitle|title)\s*:\s*["']([^"']+)["']"#,
                ],
            )
        })
        .or_else(|| meta(&page, &["og:title"]).map(|t| unescape(&t)))
        .ok_or_else(|| ExtractError::parse("RedTube: no title"))?;

    let mut formats: Vec<Format> = Vec::new();
    if let Some(sources) = json_after_re(&page, &rx(r"sources\s*:\s*")).filter(|s| s.is_object()) {
        for (k, v) in sources.as_object().into_iter().flatten() {
            if let Some(u) = v.as_str().filter(|u| u.starts_with("http") || u.starts_with("//")) {
                let mut f = Format::http(k, &crate::extract::util::abs_url(u), "mp4");
                f.height = k.parse().ok();
                formats.push(f);
            }
        }
    }
    if let Some(defs) = json_after_re(&page, &rx(r#"mediaDefinitions?["']?\s*:\s*"#)) {
        formats.extend(aylo_formats(http, &defs, &final_url, &[("Referer", &final_url)]).await);
    }
    if formats.is_empty() {
        if let Some(u) = search(&page, &[r#"<source src="(.+?)" type="video/mp4">"#]) {
            formats.push(Format::http("mp4", &u, "mp4"));
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("RedTube: the video has no files"));
    }
    let mut m = media("redtube", &id, &title, &final_url);
    m.thumbnail = meta(&page, &["og:image"]);
    m.duration = meta(&page, &["video:duration"])
        .or_else(|| search(&page, &[r"videoDuration\s*:\s*(\d+)"]))
        .and_then(|d| d.parse().ok());
    m.view_count = search(
        &page,
        &[
            r"<div[^>]*>Views</div>\s*<div[^>]*>\s*([\d,.]+)",
            r"<span[^>]*>VIEWS</span>\s*</td>\s*<td>\s*([\d,.]+)",
            r#"<span[^>]+\bclass=["']video_view_count[^>]*>\s*([\d,.]+)"#,
        ],
    )
    .and_then(|v| str_to_int(&v));
    if let Some(ld) = &ld {
        merge_ld(&mut m, ld);
    }
    // The CDN refuses its file links without the page as Referer.
    m.http_headers.insert("Referer".into(), final_url.clone());
    m.formats = formats;
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(video_id("https://www.redtube.com/38864951").as_deref(), Some("38864951"));
        assert_eq!(video_id("http://embed.redtube.com/?bgcolor=000000&id=1443286").as_deref(), Some("1443286"));
        assert_eq!(video_id("http://it.redtube.com/66418").as_deref(), Some("66418"));
        assert_eq!(video_id("https://www.redtube.com.br/103224331").as_deref(), Some("103224331"));
        assert_eq!(video_id("https://www.redtube.net/38864951").as_deref(), Some("38864951"));
        assert!(!matches("https://www.redtube.com/redtube/amateur"));
    }
}
