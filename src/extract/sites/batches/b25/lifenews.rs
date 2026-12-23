//! Life.ru: an article (`life.ru/t/<rubric>/<id>[/slug]`, and `life.ru/p/<id>`, where the old links now redirect)
//! with its `<video><source>` files and `embed.life.ru` players (one video, or a playlist "(Видео N)"), and the
//! player itself (`embed.life.ru/embed/<hash>`, `/video/<hash>`: an HLS master and the original file). The embed
//! answers "Контент недоступен" outside Russia, which is reported as GEO_BLOCKED.

use super::common::{media, rx, search};
use crate::extract::util::{date_from_unix, html_unescape, jstr, meta, unix_from_iso, url_ext, url_join};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Playlist, Result};
use serde_json::Value;

#[derive(Debug, PartialEq)]
enum Kind {
    Article(String),
    Embed(String),
}

fn kind(url: &str) -> Option<Kind> {
    if let Some(id) = search(url, &[r"^https?://embed\.life\.ru/(?:embed|video)/([\da-f]{32})"]) {
        return Some(Kind::Embed(id));
    }
    search(url, &[r"^https?://life\.ru/(?:t/[^/]+|p)/(\d+)"]).map(Kind::Article)
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// The `<video><source>` files and the embed.life.ru players of an article (JSON-escaped markup included).
fn media_links(page: &str) -> (Vec<String>, Vec<String>) {
    let page = page.replace("\\\"", "\"").replace("\\/", "/");
    let videos = rx(r#"<video[^>]+><source[^>]+src=["'](.+?)["']"#).captures_iter(&page).map(|c| html_unescape(&c[1])).collect();
    let mut iframes: Vec<String> = Vec::new();
    for c in rx(r#"<iframe[^>]+src=["']((?:https?:)?//embed\.life\.ru/(?:embed|video)/.+?)["']"#).captures_iter(&page) {
        let u = if c[1].starts_with("//") { format!("https:{}", &c[1]) } else { c[1].to_string() };
        if !iframes.contains(&u) {
            iframes.push(u);
        }
    }
    (videos, iframes)
}

async fn article(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let (final_url, page) = http.get_text(url, &[]).await?;
    let (videos, iframes) = media_links(&page);
    if videos.is_empty() && iframes.is_empty() {
        return Err(ExtractError::unavailable(format!("Life.ru: no media in article {id}")));
    }
    let title = meta(&page, &["og:title"]).map(|t| t.trim_end_matches(" - Life.ru").to_string()).unwrap_or_else(|| id.to_string());
    let description = meta(&page, &["og:description"]);
    let ts = search(&page, &[r#"<time[^>]+datetime=["']([^"']+)["']"#]).and_then(|d| unix_from_iso(&d));
    if videos.len() == 1 && iframes.is_empty() {
        let mut m = media("LifeNews", id, &title, &final_url);
        m.description = description;
        m.timestamp = ts;
        m.upload_date = ts.map(date_from_unix);
        let u = url_join(&final_url, &videos[0]);
        m.formats = vec![Format::http(&url_ext(&u).unwrap_or_else(|| "mp4".into()), &u, "mp4")];
        return Ok(Extracted::Video(m));
    }
    if iframes.len() == 1 && videos.is_empty() {
        return Ok(Extracted::Url { url: iframes[0].clone() });
    }
    let mut entries = Vec::new();
    for (i, u) in videos.iter().map(|v| url_join(&final_url, v)).chain(iframes.iter().cloned()).enumerate() {
        entries.push(Entry { url: u, id: Some(format!("{id}-video{}", i + 1)), title: Some(format!("{title} (Видео {})", i + 1)), ..Default::default() });
    }
    Ok(Extracted::Playlist(Playlist {
        id: id.to_string(),
        title,
        extractor: "LifeNews".into(),
        webpage_url: final_url,
        uploader: None,
        entries,
    }))
}

/// The formats of an embed page: its `options = {playlist: {master, original}}`, else the old `"file": "..."` links.
fn embed_formats(url: &str, page: &str) -> (Vec<Format>, Option<String>) {
    let mut out = Vec::new();
    let mut thumb = None;
    let push = |u: String, out: &mut Vec<Format>| {
        if url_ext(&u).as_deref() == Some("m3u8") {
            out.push(Format::hls("m3u8", &u));
        } else {
            let mut f = Format::http(&url_ext(&u).unwrap_or_else(|| "mp4".into()), &u, "mp4");
            f.preference = Some(1);
            out.push(f);
        }
    };
    let opts: Value = search(page, &[r"(?s)options\s*=\s*(\{.+?\});"]).and_then(|o| serde_json::from_str(&o).ok()).unwrap_or(Value::Null);
    let pl = &opts["playlist"];
    if let Some(master) = jstr(pl, &["master"]).filter(|m| url_ext(m).as_deref() == Some("m3u8")) {
        push(url_join(url, &master), &mut out);
    }
    if let Some(orig) = jstr(pl, &["original"]) {
        push(url_join(url, &orig), &mut out);
    }
    thumb = jstr(pl, &["image"]).or(thumb);
    if out.is_empty() {
        for c in rx(r#""file"\s*:\s*"([^"]+)"#).captures_iter(page) {
            push(url_join(url, &c[1].replace("\\/", "/")), &mut out);
        }
    }
    let thumb = thumb.or_else(|| search(page, &[r#""image"\s*:\s*"([^"]+)"#]));
    (out, thumb)
}

async fn embed(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let (_, page) = http.get_text(url, &[]).await?;
    let (formats, thumb) = embed_formats(url, &page);
    if formats.is_empty() {
        if page.contains("Контент недоступен") || page.contains("КОНТЕНТ НЕДОСТУПЕН") {
            return Err(ExtractError::new("GEO_BLOCKED", "Life.ru: the player says the content is not available (outside Russia)"));
        }
        return Err(ExtractError::unavailable("Life.ru: the player has no video"));
    }
    let mut m = media("LifeEmbed", id, id, url);
    m.thumbnail = thumb;
    m.formats = formats;
    Ok(Extracted::Video(m))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Article(id) => article(http, url, &id).await,
        Kind::Embed(id) => embed(http, url, &id).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(kind("https://life.ru/t/новости/98736"), Some(Kind::Article("98736".into())));
        assert_eq!(kind("https://life.ru/t/%D0%BD%D0%BE%D0%B2%D0%BE%D1%81%D1%82%D0%B8/153461"), Some(Kind::Article("153461".into())));
        assert_eq!(kind("https://life.ru/t/новости/411489/manuel_vals"), Some(Kind::Article("411489".into())));
        assert_eq!(kind("https://life.ru/p/98736"), Some(Kind::Article("98736".into())));
        assert_eq!(kind("http://embed.life.ru/embed/e50c2dec2867350528e2574c899b8291"), Some(Kind::Embed("e50c2dec2867350528e2574c899b8291".into())));
        assert_eq!(kind("https://embed.life.ru/video/e50c2dec2867350528e2574c899b8291"), Some(Kind::Embed("e50c2dec2867350528e2574c899b8291".into())));
        assert!(kind("https://life.ru/s/novosti").is_none());
    }

    #[test]
    fn parsing() {
        // As life.ru serves it now: the article's widgets in JSON-escaped HTML.
        let page = r#"{"rawContent":"<p><iframe class=\"medialib-video\" src=\"//embed.life.ru/embed/e4a31c2516d2f80205bcc0370c63ff71\" allowfullscreen>"} <iframe class="medialib-video" src="//embed.life.ru/embed/e4a31c2516d2f80205bcc0370c63ff71">"#;
        let (v, i) = media_links(page);
        assert!(v.is_empty());
        assert_eq!(i, vec!["https://embed.life.ru/embed/e4a31c2516d2f80205bcc0370c63ff71".to_string()]);
        let (v, _) = media_links(r#"<video controls><source src="/media/a.mp4" type="video/mp4"></video>"#);
        assert_eq!(v, vec!["/media/a.mp4".to_string()]);
        let e = r#"<script>var options = {"playlist": {"master": "/hls/x/master.m3u8", "original": "https://cdn.life.ru/x.mp4", "image": "https://cdn.life.ru/x.jpg"}};</script>"#;
        let (f, t) = embed_formats("https://embed.life.ru/embed/x", e);
        assert_eq!(f.len(), 2);
        assert_eq!(f[0].url, "https://embed.life.ru/hls/x/master.m3u8");
        assert_eq!(f[1].format_id, "mp4");
        assert_eq!(t.as_deref(), Some("https://cdn.life.ru/x.jpg"));
        let (f, _) = embed_formats("https://embed.life.ru/embed/x", r#"jwplayer().setup({"file": "https:\/\/cdn\/a.m3u8"})"#);
        assert_eq!(f[0].protocol, crate::extract::Protocol::M3u8);
    }
}
