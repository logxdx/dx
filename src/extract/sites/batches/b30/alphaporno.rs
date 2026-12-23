//! AlphaPorno (`alphaporno.com/videos/<slug>/`): the page's HTML5 player files and its `og:video` metadata.

use super::common::{bravo_page, search, search_html};
use crate::extract::util::{meta, path_parts};
use crate::extract::{ExtractError, Extracted, Http, Result};

fn slug(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    if !matches!(u.host_str()?, "alphaporno.com" | "www.alphaporno.com") {
        return None;
    }
    let p = path_parts(url);
    match p.as_slice() {
        [v, s, ..] if v == "videos" && !s.is_empty() => Some(s.clone()),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    slug(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let display = slug(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page_url, html) = http.get_text(url, &[]).await?;
    let mut m = bravo_page(&page_url, &html).ok_or_else(|| ExtractError::unavailable("AlphaPorno: no video on this page"))?;
    m.id = search(&html, &[r"video_id\s*:\s*'([^']+)'", r"params\['video_id'\]\s*=\s*(\d+)", r"video_id=(\d+)"]).unwrap_or(display);
    m.title = search_html(&html, &[r#"<meta content="([^"]+)" itemprop="description">"#, r#"class="title" itemprop="name">([^<]+)<"#, r"(?s)<h1[^>]*>(.*?)</h1>"])
        .or_else(|| meta(&html, &["og:title"]).map(|t| t.trim_end_matches(" - Alpha Porno").to_string()))
        .unwrap_or_else(|| m.id.clone());
    m.extractor = "AlphaPorno".into();
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(
            slug("http://www.alphaporno.com/videos/sensual-striptease-porn-with-samantha-alexandra/").as_deref(),
            Some("sensual-striptease-porn-with-samantha-alexandra")
        );
        assert!(!matches("https://www.alphaporno.com/categories/anal/"));
        assert!(!matches("https://www.alphaporno.com/videos/"));
    }
}
