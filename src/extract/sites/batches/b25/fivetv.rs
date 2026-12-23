//! Pyaty Kanal (`5-tv.ru/<section>/<id>/`, `5-tv.ru/<project>/`): the page's player names the MP4 (`data-href`),
//! with the title, description, image and duration from its Open Graph tags.

use super::common::{media, search};
use crate::extract::util::{html_title, html_unescape, json_ld, jstr, meta};
use crate::extract::{ExtractError, Extracted, Format, Http, Result};

/// The id (a number in the path) or the project path of a link.
fn video_id(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    let h = u.host_str()?.to_ascii_lowercase();
    if h != "5-tv.ru" && h != "www.5-tv.ru" {
        return None;
    }
    search(u.path(), &[r"^/(?:[^/]+/)+(\d+)", r"^/([^/?#]+)/?$"])
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn video_url(page: &str) -> Option<String> {
    search(
        page,
        &[
            r#"<div[^>]+?class="(?:flow)?player[^>]+?data-href="([^"]+)""#,
            r#"<a[^>]+?href="([^"]+)"[^>]+?class="videoplayer""#,
            r#"<video[^>]*class="player__video"[^>]*>\s*<source[^>]+src="([^"]+)""#,
        ],
    )
    .map(|u| html_unescape(&u))
    .or_else(|| json_ld(page).iter().find_map(|v| jstr(v, &["contentUrl"])))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (final_url, page) = http.get_text(url, &[]).await?;
    let file = video_url(&page).ok_or_else(|| ExtractError::unavailable("5-tv.ru: no video on the page"))?;
    let title = meta(&page, &["og:title"]).or_else(|| html_title(&page)).unwrap_or_else(|| id.clone());
    let mut m = media("FiveTV", &id, &title, &final_url);
    m.description = meta(&page, &["og:description"]);
    m.thumbnail = meta(&page, &["og:image"]);
    m.duration = meta(&page, &["video:duration", "og:video:duration"]).and_then(|d| d.parse().ok());
    m.formats = vec![if file.contains(".m3u8") { Format::hls("hls", &file) } else { Format::http("mp4", &file, "mp4") }];
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_page() {
        assert_eq!(video_id("http://5-tv.ru/news/96814/").as_deref(), Some("96814"));
        assert_eq!(video_id("http://www.5-tv.ru/glavnoe/broadcasts/508645/").as_deref(), Some("508645"));
        assert_eq!(video_id("http://5-tv.ru/films/1507502/").as_deref(), Some("1507502"));
        assert_eq!(video_id("http://5-tv.ru/angel/").as_deref(), Some("angel"));
        assert_eq!(video_id("http://www.5-tv.ru/schedule/?iframe=true&width=900&height=450").as_deref(), Some("schedule"));
        assert!(video_id("http://5-tv.ru/").is_none());
        // As 5-tv.ru serves its player (attributes over several lines).
        let page = "<div class=\"player player--news\"\n title=\"\"\n data-embed-url=\"https://www.5-tv.ru/player/96814\"\n data-ga=\"\" data-href=\"https://vod5tv.cdnvideo.ru/shared/files/201505/1_377752.mp4\" data-item-id=\"96814\">";
        assert_eq!(video_url(page).as_deref(), Some("https://vod5tv.cdnvideo.ru/shared/files/201505/1_377752.mp4"));
    }
}
