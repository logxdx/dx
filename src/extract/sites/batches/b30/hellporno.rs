//! HellPorno (`hellporno.com/videos/<slug>/`, `hellporno.net/v/<id>/`): the page's HTML5 player files (360p, 720p)
//! and its `og:video` metadata.

use super::common::{bravo_page, search, search_html};
use crate::extract::util::{html_title, meta, path_parts};
use crate::extract::{ExtractError, Extracted, Http, Result};

fn display_id(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    let h = u.host_str()?.trim_start_matches("www.");
    let p = path_parts(url);
    match (h, p.as_slice()) {
        ("hellporno.com", [v, s, ..]) if v == "videos" && !s.is_empty() => Some(s.clone()),
        ("hellporno.net", [v, s, ..]) if v == "v" && !s.is_empty() => Some(s.clone()),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    display_id(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let display = display_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page_url, html) = http.get_text(url, &[]).await?;
    let mut m = bravo_page(&page_url, &html).ok_or_else(|| ExtractError::unavailable("HellPorno: no video on this page"))?;
    m.id = search(&html, &[r#"chs_object\s*=\s*["'](\d+)"#, r#"params\[["']video_id["']\]\s*=\s*(\d+)"#]).unwrap_or(display);
    m.title = html_title(&html)
        .map(|t| t.trim_end_matches(" - Hell Porno").to_string())
        .or_else(|| meta(&html, &["og:title"]))
        .unwrap_or_else(|| m.id.clone());
    m.description = search_html(&html, &[r#"class=["']desc_video_view_v2[^>]+>([^<]+)"#]).or_else(|| meta(&html, &["og:description"]));
    m.view_count = search(&html, &[r">Views\s+(\d+)"]).and_then(|v| v.parse().ok());
    m.extractor = "HellPorno".into();
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(
            display_id("http://hellporno.com/videos/dixie-is-posing-with-naked-ass-very-erotic/").as_deref(),
            Some("dixie-is-posing-with-naked-ass-very-erotic")
        );
        assert_eq!(display_id("http://hellporno.net/v/186271/").as_deref(), Some("186271"));
        assert!(!matches("http://hellporno.com/v/186271/"));
        assert!(!matches("https://hellporno.com/categories/"));
    }
}
