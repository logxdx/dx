//! NewsPicks movie series episodes (`newspicks.com/movie-series/<series>/?movieId=<id>`), as yt-dlp's NewsPicks: the
//! page's Next.js data holds the episode and its HLS link. A Premium episode watched without the member's cookies
//! plays only its free preview.

use super::common::{clean_html, rx, search};
use crate::extract::util::{date_from_unix, jstr, query_param, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

fn series(url: &str) -> Option<String> {
    rx(r"^https?://newspicks\.com/movie-series/([^?/#]+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    series(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    series(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let id = query_param(url, "movieId").ok_or_else(|| ExtractError::parse("NewsPicks: the link names no movieId"))?;
    let (final_url, page) = http.get_text(url, &[]).await?;
    let next: serde_json::Value = search(&page, &[r#"(?s)<script[^>]+id=["']__NEXT_DATA__["'][^>]*>(.*?)</script>"#])
        .and_then(|j| serde_json::from_str(&j).ok())
        .ok_or_else(|| ExtractError::parse("NewsPicks: no Next.js data in the page"))?;
    let fragment = next.pointer("/props/pageProps/fragment").ok_or_else(|| ExtractError::parse("NewsPicks: no episode data"))?;
    let movie = fragment.get("movie").filter(|m| m.is_object()).ok_or_else(|| ExtractError::unavailable("NewsPicks: no such episode"))?;
    let m3u8 = jstr(movie, &["movieUrl"]).filter(|u| u.starts_with("http")).ok_or_else(|| {
        ExtractError::login("NewsPicks: this episode has no stream without a Premium account; try --cookies")
    })?;
    let partial = jstr(movie, &["viewable"]).as_deref() == Some("PARTIAL_FREE") && movie.get("canWatch").and_then(|b| b.as_bool()) != Some(true);
    if partial {
        tracing::warn!("NewsPicks: the full video is for Premium members; without their cookies only the preview downloads");
    }
    let ts = jstr(movie, &["published"]).and_then(|s| unix_from_iso(&s));
    let cast: Vec<String> = movie
        .get("relatedUsers")
        .and_then(|a| a.as_array())
        .into_iter()
        .flatten()
        .filter_map(|u| jstr(u, &["displayName"]))
        .filter(|s| !s.is_empty())
        .collect();
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(movie, &["title"]).unwrap_or(id),
        extractor: "newspicks".into(),
        webpage_url: final_url,
        description: jstr(movie, &["explanation"]).map(|d| clean_html(&d)).filter(|d| !d.is_empty()),
        uploader: (!cast.is_empty()).then(|| cast.join(", ")),
        playlist: jstr(fragment, &["series", "title"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnail: jstr(movie, &["image"]).or_else(|| jstr(movie, &["coverImageUrl"])),
        formats: vec![Format::hls("hls", &m3u8)],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(series("https://newspicks.com/movie-series/11/?movieId=1813").as_deref(), Some("11"));
        assert!(matches("https://newspicks.com/movie-series/158/?movieId=3932"));
        assert!(!matches("https://newspicks.com/news/123"));
    }
}
