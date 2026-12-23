//! Digiview (`ladigitale.dev/digiview/#/v/<id>`): a La Digitale page that shows a YouTube video (optionally a cut of
//! it) under its own title. The site's API names the YouTube video, which dx's YouTube extractor fetches under the
//! Digiview id, title and description (yt-dlp's `url_transparent`). The cut (`debut`/`fin`) is noted in the
//! description; dx downloads the whole video.

use super::common::{clean_html, post_any_status, search};
use crate::extract::sites::youtube;
use crate::extract::util::{jstr, ju64};
use crate::extract::{ExtractError, Extracted, Http, Result};

fn video_id(url: &str) -> Option<String> {
    search(url, &[r"^https?://(?:www\.)?ladigitale\.dev/digiview/#/v/([0-9a-f]+)"])
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, d) = post_any_status(
        http,
        "https://ladigitale.dev/digiview/inc/recuperer_video.php",
        &[("id", &id)],
        None,
        &[("Origin", "https://ladigitale.dev"), ("Referer", "https://ladigitale.dev/digiview/")],
    )
    .await
    .map_err(|e| if e.code == "EXTRACT_FAILED" { ExtractError::unavailable("Digiview: no such video") } else { e })?;
    let yt = jstr(&d, &["videoId"]).ok_or_else(|| ExtractError::unavailable("Digiview: no such video"))?;
    let got = youtube::extract(http, &format!("https://www.youtube.com/watch?v={yt}")).await?;
    let Extracted::Video(mut m) = got else { return Ok(got) };
    m.id = id.clone();
    // webpage_url stays the YouTube watch page: dx refreshes expired YouTube stream links from it.
    if let Some(t) = jstr(&d, &["titre"]) {
        m.title = t;
    }
    let desc = jstr(&d, &["description"]).map(|s| clean_html(&s)).filter(|s| !s.is_empty());
    let cut = match (ju64(&d, &["debut"]), ju64(&d, &["fin"])) {
        (Some(a), Some(b)) if b > a && (a > 0 || m.duration.is_some_and(|dur| (b as f64) < dur - 1.0)) => Some(format!("Digiview section: {a}s to {b}s")),
        _ => None,
    };
    m.description = match (desc, cut) {
        (Some(d), Some(c)) => Some(format!("{d}\n\n{c}")),
        (Some(d), None) => Some(d),
        (None, Some(c)) => Some(c),
        (None, None) => m.description,
    };
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(video_id("https://ladigitale.dev/digiview/#/v/67a8e50aee2ec").as_deref(), Some("67a8e50aee2ec"));
        assert!(video_id("https://ladigitale.dev/digiview/").is_none());
        assert!(video_id("https://ladigitale.dev/digiview/#/v/xyz").is_none());
    }
}
