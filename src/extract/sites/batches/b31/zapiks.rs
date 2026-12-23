//! Zapiks (`zapiks.fr/<slug>.html`, `zapiks.com/<slug>.html`, `zapiks.fr/index.php?...media_id=<n>`): the player's
//! `data-playlist` lists the MP4 renditions; pages that embed a YouTube or Vimeo video are handed on, and player
//! iframes (`index.php?action=playerIframe`) lead back to their video page.

use super::common::{clean_html, find_all, search};
use crate::extract::util::{abs_url, html_unescape, jstr, parse_duration, path_parts, query_param, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

fn display_id(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    let h = u.host_str()?.trim_start_matches("www.");
    if h != "zapiks.fr" && h != "zapiks.com" {
        return None;
    }
    let p = path_parts(url);
    match p.as_slice() {
        [page] if page == "index.php" && h == "zapiks.fr" => query_param(url, "media_id").filter(|m| !m.is_empty() && m.chars().all(|c| c.is_ascii_digit())),
        [page] => {
            let s = page.strip_suffix(".html")?;
            (!s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '-')).then(|| s.to_string())
        }
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    display_id(url).is_some()
}

/// The iframe of the page's `embed-container` (a YouTube or Vimeo embed), when it isn't Zapiks's own player.
fn foreign_embed(html: &str) -> Option<String> {
    let block = search(html, &[r#"(?s)class="embed-container">(.{0,600})"#])?;
    let src = search(&block, &[r#"^\s*<iframe\b[^>]*\bsrc=["']([^"']+)"#])?;
    let u = abs_url(&html_unescape(&src));
    (!u.contains("zapiks.")).then_some(u)
}

fn formats(playlist: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    for s in playlist["sources"].as_array().into_iter().flatten() {
        let Some(u) = jstr(s, &["file"]).filter(|u| u.starts_with("http")) else { continue };
        let label = jstr(s, &["label"]);
        let mut f = Format::http(label.as_deref().unwrap_or("mp4"), &u, "mp4");
        f.height = label.as_deref().and_then(|l| l.trim_end_matches('p').parse().ok());
        out.push(f);
    }
    out
}

fn media(html: &str, display: &str, url: &str) -> Result<Media> {
    let raw = search(html, &[r#"(?s)video-responsive[^>]*?\bdata-playlist='([^']*)'"#]).ok_or_else(|| ExtractError::unavailable("Zapiks: no video on this page"))?;
    let list: Value = serde_json::from_str(&html_unescape(&raw)).map_err(|e| ExtractError::parse(format!("Zapiks: bad playlist ({e})")))?;
    let item = list.get(0).cloned().unwrap_or(list);
    let formats = formats(&item);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Zapiks: no video file for this page"));
    }
    let id = item["mediaid"].as_u64().map(|n| n.to_string()).or_else(|| jstr(&item, &["mediaid"])).unwrap_or_else(|| display.to_string());
    let ts = search(html, &[r#"<meta itemprop="uploadDate" content="([^"]+)""#]).and_then(|d| unix_from_iso(&d));
    let uploader_link = search(html, &[r#"(?s)class="video-content-user-link" href="([^"]*)"\s*>(?:.*?)</a>"#]);
    Ok(Media {
        id,
        title: jstr(&item, &["title"]).and_then(|t| clean_html(&t)).unwrap_or_else(|| display.to_string()),
        extractor: "Zapiks".into(),
        webpage_url: url.to_string(),
        thumbnail: jstr(&item, &["image"]).filter(|u| u.starts_with("http")),
        duration: search(html, &[r#"<meta itemprop="duration" content="([^"]+)""#]).and_then(|d| parse_duration(&d)),
        timestamp: ts,
        upload_date: ts.map(crate::extract::util::date_from_unix),
        description: search(html, &[r#"(?s)class="description-text[^"]*">(.*?)</div>"#]).and_then(|d| clean_html(&d)),
        tags: find_all(html, r#"<a[^>]+title="([^"]+)"[^>]*class="[^"]*\bbs-label"#).into_iter().filter_map(|t| clean_html(&t)).collect(),
        view_count: search(html, &[r#"content="UserPlays:(\d+)""#]).and_then(|v| v.parse().ok()),
        uploader: search(html, &[r#"(?s)class="video-content-user-link"[^>]*>(.*?)</a>"#]).and_then(|u| clean_html(&u)),
        uploader_id: uploader_link.and_then(|l| search(&l, &[r"/pro(?:fil)?/([^/?#]+)/?"])),
        formats,
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let display = display_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page_url, html) = http.get_text(url, &[]).await?;
    if let Some(embed) = foreign_embed(&html) {
        return Ok(Extracted::Url { url: embed });
    }
    if path_parts(url).first().map(String::as_str) == Some("index.php") {
        if let Some(page) = search(&html, &[r#"(?s)video-responsive[^>]*?\bdata-media-url="(https?://[^"]+)""#]) {
            return Ok(Extracted::Url { url: html_unescape(&page) });
        }
    }
    Ok(Extracted::Video(media(&html, &display, &page_url)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(display_id("https://www.zapiks.fr/ep2s3-bon-appetit-eh-be-viva.html").as_deref(), Some("ep2s3-bon-appetit-eh-be-viva"));
        assert_eq!(display_id("https://www.zapiks.com/live-fwt18-vallnord-arcalis-.html").as_deref(), Some("live-fwt18-vallnord-arcalis-"));
        assert_eq!(display_id("https://www.zapiks.fr/index.php?action=playerIframe&media_id=164049").as_deref(), Some("164049"));
        assert!(!matches("https://www.zapiks.fr/"));
        assert!(!matches("https://www.zapiks.fr/pro/bonappetit/"));
    }

    #[test]
    fn page() {
        let html = r#"<div class="embed-container">
            <div class="video video-responsive js-video-player" id="video80798" data-lang="fr" data-playlist='[{"title":"EP2S3 - Bon Appétit","mediaid":80798,"image":"https:\/\/zpks.com\/a.jpg","sources":[{"file":"https:\/\/zpks.com\/a-1280.mp4","label":"720p"},{"file":"https:\/\/zpks.com\/a-640.mp4","label":"360p"}]}]'></div></div>
            <meta itemprop="duration" content="08:48"/><meta itemprop="uploadDate" content="2013-01-24 16:29:32"/>
            <a class="video-content-user-link" href="/pro/bonappetit/"><strong>BonAppetit</strong></a>
            <a href="/_Pyrenees/" title="pyrénées" class="tag70 bs-label">
            <meta itemprop="interactionCount" content="UserPlays:73714"/>"#;
        assert!(foreign_embed(html).is_none());
        let m = media(html, "x", "u").unwrap();
        assert_eq!(m.id, "80798");
        assert_eq!(m.title, "EP2S3 - Bon Appétit");
        assert_eq!(m.formats[0].height, Some(720));
        assert_eq!(m.duration, Some(528.0));
        assert_eq!(m.upload_date.as_deref(), Some("20130124"));
        assert_eq!(m.uploader.as_deref(), Some("BonAppetit"));
        assert_eq!(m.uploader_id.as_deref(), Some("bonappetit"));
        assert_eq!(m.tags, vec!["pyrénées"]);
        assert_eq!(m.view_count, Some(73714));
        let yt = r#"<div class="embed-container">
            <iframe width="480" src="//www.youtube.com/embed/UBAABvegu2M" frameborder="0"></iframe></div>"#;
        assert_eq!(foreign_embed(yt).as_deref(), Some("https://www.youtube.com/embed/UBAABvegu2M"));
    }
}
