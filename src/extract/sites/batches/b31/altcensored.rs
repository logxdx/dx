//! altCensored (`altcensored.com/watch?v=<id>`, `/embed/<id>`, channels at `/channel/<id>`): a watch page is the
//! Internet Archive copy `archive.org/details/youtube-<id>`, handed to dx's archive.org extractor. Channel pages list
//! the watch links, page by page; the site sits behind an Anubis proof-of-work check, answered BLOCKED (dx doesn't
//! solve it; `--cookies` from a browser that passed it work).

use super::common::{find_all, search};
use crate::extract::util::{html_unescape, path_parts, query_param};
use crate::extract::{Entry, ExtractError, Extracted, Http, Playlist, Result};

enum Kind {
    Video(String),
    Channel(String),
}

fn kind(url: &str) -> Option<Kind> {
    let u = url::Url::parse(url).ok()?;
    if u.host_str()?.trim_start_matches("www.") != "altcensored.com" {
        return None;
    }
    let p = path_parts(url);
    match p.as_slice() {
        [w] if w == "watch" => query_param(url, "v").filter(|v| !v.is_empty()).map(Kind::Video),
        [e, id] if e == "embed" => Some(Kind::Video(id.clone())),
        [c, id, ..] if c == "channel" && !id.starts_with("page") && !id.starts_with("table") => Some(Kind::Channel(id.clone())),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn challenged(html: &str) -> bool {
    html.contains("anubis_challenge") || html.contains("/.within.website/")
}

fn page_count(html: &str) -> usize {
    find_all(html, r#"<a[^>]+href="/channel/[\w-]+/page/(\d+)">\d+</a>"#).iter().filter_map(|n| n.parse().ok()).max().unwrap_or(1)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Video(id) => Ok(Extracted::Url { url: format!("https://archive.org/details/youtube-{id}") }),
        Kind::Channel(id) => {
            let (_, html) = http.get_text(url, &[]).await?;
            if challenged(&html) {
                return Err(ExtractError::blocked("altcensored.com"));
            }
            let title = search(&html, &[r#"<meta[^>]+name="altcen_title"[^>]+content="([^"]*)""#, r#"<meta[^>]+content="([^"]*)"[^>]+name="altcen_title""#])
                .map(|t| html_unescape(&t))
                .unwrap_or_else(|| id.clone());
            let mut entries: Vec<Entry> = Vec::new();
            for n in 1..=page_count(&html) {
                let page = if n == 1 { html.clone() } else { http.get_text(&format!("https://altcensored.com/channel/{id}/page/{n}"), &[]).await?.1 };
                for v in find_all(&page, r#"<a[^>]+href="/watch\?v=([^"&]+)"#) {
                    if !entries.iter().any(|e| e.id.as_deref() == Some(v.as_str())) {
                        entries.push(Entry { url: format!("https://www.altcensored.com/watch?v={v}"), id: Some(v), ..Default::default() });
                    }
                }
            }
            if entries.is_empty() {
                return Err(ExtractError::unavailable("altCensored: no videos on this channel"));
            }
            Ok(Extracted::Playlist(Playlist { id, title, extractor: "altcensored:channel".into(), webpage_url: url.to_string(), entries, ..Default::default() }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert!(matches!(kind("https://www.altcensored.com/watch?v=k0srjLSkga8"), Some(Kind::Video(v)) if v == "k0srjLSkga8"));
        assert!(matches!(kind("https://altcensored.com/embed/k0srjLSkga8"), Some(Kind::Video(_))));
        assert!(matches!(kind("https://www.altcensored.com/channel/UCFPTO55xxHqFqkzRZHu4kcw"), Some(Kind::Channel(c)) if c == "UCFPTO55xxHqFqkzRZHu4kcw"));
        assert!(!matches("https://altcensored.com/channel/page/2"));
        assert!(!matches("https://altcensored.com/channel/table"));
    }

    #[test]
    fn pages() {
        let html = r#"<a href="/channel/UC9/page/2">2</a><a href="/channel/UC9/page/4">4</a><a href="/watch?v=abc">"#;
        assert_eq!(page_count(html), 4);
        assert!(challenged(r#"<script id="anubis_challenge" type="application/json">"#));
    }
}
