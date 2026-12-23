//! Internazionale videos (`internazionale.it/video/[YYYY/MM/DD/]<slug>`): the page's player `data-` attributes give
//! the job id and path of an HLS and a DASH rendition, on `video.internazionale.it`, or on `video-ita.` for videos
//! licensed in Italy only (those answer 403 elsewhere, reported as GEO_BLOCKED).

use super::common::{media, search};
use crate::extract::util::{date_from_unix, html_unescape, meta, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Result};

fn display_id(url: &str) -> Option<String> {
    search(url, &[r"^https?://(?:www\.)?internazionale\.it/video/(?:[^/]+/)*([^/?#&]+)"])
}

pub fn matches(url: &str) -> bool {
    display_id(url).is_some()
}

fn data(page: &str, name: &str) -> Option<String> {
    search(page, &[&format!(r#"data-{}="([^"]+)""#, regex::escape(name)), &format!(r"data-{}='([^']+)'", regex::escape(name))]).map(|v| html_unescape(&v))
}

/// The base link of the renditions (`<base>m3u8`, `<base>mpd`).
fn video_base(page: &str) -> Option<(String, String, bool)> {
    let id = data(page, "job-id")?;
    let path = data(page, "video-path")?;
    let abroad = data(page, "video-available_abroad").map_or(true, |v| v == "1");
    Some((format!("https://video{}.internazionale.it/{path}/{id}.", if abroad { "" } else { "-ita" }), id, abroad))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let display = display_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http.get_text(url, &[]).await?;
    let (base, id, abroad) = video_base(&page).ok_or_else(|| ExtractError::parse("Internazionale: no video player in the page"))?;
    if !abroad {
        // The Italy-only host answers 403 outside Italy; say so instead of failing on the download.
        if let Err(e) = http.probe(&format!("{base}m3u8"), &[]).await {
            if e.code == "HTTP_FORBIDDEN" {
                return Err(ExtractError::new("GEO_BLOCKED", "Internazionale: this video is only available in Italy"));
            }
        }
    }
    let title = data(&page, "video-title").or_else(|| meta(&page, &["og:title"])).unwrap_or_else(|| display.clone());
    let mut m = media("Internazionale", &id, &title, url);
    m.thumbnail = meta(&page, &["og:image"]);
    m.description = meta(&page, &["og:description"]);
    m.timestamp = meta(&page, &["article:published_time"]).and_then(|t| unix_from_iso(&t));
    m.upload_date = m.timestamp.map(date_from_unix);
    m.formats = vec![Format::hls("hls", &format!("{base}m3u8")), Format::dash("dash", &format!("{base}mpd"))];
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_attrs() {
        assert_eq!(
            display_id("https://www.internazionale.it/video/2015/02/19/richard-linklater-racconta-una-scena-di-boyhood").as_deref(),
            Some("richard-linklater-racconta-una-scena-di-boyhood")
        );
        assert!(display_id("https://www.internazionale.it/notizie/2015/x").is_none());
        let page = r#"<div data-video-title="Usiamo il telefono" data-video-path="2018/08/24/761344_f3e3" data-job-id="761344" data-video-available_abroad="0">"#;
        let (b, id, abroad) = video_base(page).unwrap();
        assert_eq!((b.as_str(), id.as_str(), abroad), ("https://video-ita.internazionale.it/2018/08/24/761344_f3e3/761344.", "761344", false));
        let page = page.replace(r#"abroad="0""#, r#"abroad="1""#);
        assert!(video_base(&page).unwrap().0.starts_with("https://video.internazionale.it/"));
    }
}
