//! Yorkshire Film Archive (`www.yfanefa.com/<path>`: records, news and other pages with a film): the page's
//! `iwPlayer.options[...]` JSON names the (signed) HLS playlist or file, the preview image and the duration.
//! Claimed for every path of the site, as yt-dlp does; pages without a player answer VIDEO_UNAVAILABLE.

use super::common::re;
use crate::extract::util::{html_title, jnum, json_after_re, jstr, meta, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;
use std::sync::OnceLock;

fn page_path(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?yfanefa\.com/([^?#]+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    page_path(url).is_some()
}

fn player_options(html: &str) -> Option<Value> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    json_after_re(html, re(&RE, r#"iwPlayer\.options\["[\w.]+"\]\s*="#)).filter(Value::is_object)
}

fn media(path: &str, player: &Value, html: &str, url: &str) -> Result<Media> {
    let base = jstr(player, &["url"]).ok_or_else(|| ExtractError::unavailable("Yorkshire Film Archive: no film on this page"))?;
    let link = format!("{base}{}", jstr(player, &["signature"]).unwrap_or_default());
    let formats = if url_ext(&link).as_deref() == Some("m3u8") { vec![Format::hls("hls", &link)] } else { vec![Format::http("http", &link, "mp4")] };
    let title = meta(html, &["og:title"])
        .or_else(|| html_title(html).map(|t| t.trim_end_matches(" | Yorkshire Film Archive").to_string()))
        .unwrap_or_else(|| path.to_string());
    Ok(Media {
        id: path.trim_matches('/').replace('/', "-"),
        title,
        extractor: "yfanefa".into(),
        webpage_url: url.to_string(),
        thumbnail: jstr(player, &["preview"]).filter(|u| u.starts_with("http")),
        duration: jnum(player, &["duration"]).map(f64::trunc).filter(|d| *d > 0.0),
        formats,
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let path = page_path(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(url, &[]).await?;
    let player = player_options(&html).ok_or_else(|| ExtractError::unavailable("Yorkshire Film Archive: no film on this page"))?;
    Ok(Extracted::Video(media(&path, &player, &html, url)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_page() {
        assert_eq!(page_path("https://www.yfanefa.com/record/2717").as_deref(), Some("record/2717"));
        assert_eq!(page_path("https://www.yfanefa.com/evaluating_nature_matters").as_deref(), Some("evaluating_nature_matters"));
        assert!(!matches("https://www.yfanefa.com/"));
        let html = r#"<meta property="og:title" content="THE HALLAMSHIRE RIFLES"><script>iwPlayer.options["ImagenPlayer"]= {"url":"https:\/\/media.yfanefa.com\/storage\/v1\/hls\/0x06.m3u8","signature":"?sig=abc&d=1","preview":"https:\/\/media.yfanefa.com\/storage\/v1\/file\/0x06?sig=x","duration":5239};</script>"#;
        let p = player_options(html).unwrap();
        let m = media("record/2717", &p, html, "u").unwrap();
        assert_eq!(m.id, "record-2717");
        assert_eq!(m.formats[0].url, "https://media.yfanefa.com/storage/v1/hls/0x06.m3u8?sig=abc&d=1");
        assert_eq!(m.formats[0].protocol, crate::extract::Protocol::M3u8);
        assert_eq!(m.duration, Some(5239.0));
    }
}
