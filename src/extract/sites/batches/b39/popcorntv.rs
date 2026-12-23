//! PopcornTV (yt-dlp's PopcornTV): `<section>.popcorntv.it/guarda/<slug>/<id>`. The watch page names its HLS
//! stream in a schema.org `<link itemprop="contentUrl|embedUrl" href=...>`, with the title, description, upload
//! date, duration (minutes) and view count in the page's microdata.

use super::common::{attrs, clean_html, meta_any, rx, search, unified_timestamp};
use crate::extract::util::{date_from_unix, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

fn parse(url: &str) -> Option<(String, String)> {
    let c = rx(r"^https?://[^/]+\.popcorntv\.it/guarda/([^/]+)/(\d+)").captures(url)?;
    Some((c[1].to_string(), c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    parse(url).is_some()
}

fn stream_link(html: &str) -> Option<String> {
    let tag = search(html, &[r#"(<link[^>]+itemprop=["'](?:content|embed)Url[^>]*>)"#])?;
    attrs(&tag).get("href").cloned().filter(|h| h.starts_with("http"))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (display_id, id) = parse(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(url, &[]).await?;
    let m3u8 = stream_link(&html).ok_or_else(|| ExtractError::unavailable("PopcornTV: no video on this page"))?;
    let title = search(&html, &[r#"<h1[^>]+itemprop=["']name[^>]*>([^<]+)"#])
        .map(|t| clean_html(&t))
        .or_else(|| meta_any(&html, &["og:title"]))
        .unwrap_or_else(|| display_id.clone());
    let ts = meta_any(&html, &["uploaddate"]).and_then(|d| unix_from_iso(&d).or_else(|| unified_timestamp(&d)));
    Ok(Extracted::Video(Media {
        id,
        title,
        extractor: "PopcornTV".into(),
        webpage_url: url.into(),
        description: search(&html, &[r#"(?s)<article[^>]+itemprop=["']description[^>]*>(.+?)</article>"#]).map(|d| clean_html(&d)),
        thumbnail: meta_any(&html, &["og:image"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: meta_any(&html, &["duration"]).and_then(|d| d.trim().parse::<f64>().ok()).map(|m| m * 60.0),
        view_count: meta_any(&html, &["interactioncount"]).and_then(|v| v.trim().parse().ok()),
        formats: vec![Format::hls("hls", &m3u8)],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_link() {
        assert_eq!(parse("https://animemanga.popcorntv.it/guarda/food-wars-battaglie-culinarie-episodio-01/9183"), Some(("food-wars-battaglie-culinarie-episodio-01".into(), "9183".into())));
        assert!(matches("https://cinema.popcorntv.it/guarda/smash-cut/10433"));
        assert!(!matches("https://popcorntv.it/cinema/anthony-mackie/"));
        assert_eq!(stream_link(r#"<link itemprop="contentUrl" href="https://hls.popcorntv.it/x/master.m3u8">"#).as_deref(), Some("https://hls.popcorntv.it/x/master.m3u8"));
    }
}
