//! EroProfile (`eroprofile.com/m/videos/view/<slug>`, albums `eroprofile.com/m/videos/album/<slug>`): a video's
//! HTML5 `<source>` files, an album's pages as a playlist. Videos marked members-only answer LOGIN_REQUIRED unless
//! `--cookies` carries a session.

use super::common::{find_all, search, search_html};
use crate::extract::util::{html_unescape, path_parts, url_ext, url_join};
use crate::extract::{ExtractError, Extracted, Entry, Format, Http, Media, Playlist, Result};

/// ("view" | "album", slug).
fn parse(url: &str) -> Option<(String, String)> {
    let u = url::Url::parse(url).ok()?;
    if !matches!(u.scheme(), "http" | "https") || !matches!(u.host_str(), Some("eroprofile.com" | "www.eroprofile.com")) {
        return None;
    }
    let p = path_parts(url);
    match p.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["m", "videos", kind @ ("view" | "album"), slug, ..] if !slug.is_empty() => Some((kind.to_string(), slug.to_string())),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    parse(url).is_some()
}

/// The `<source>` files of the page's `<video>` (and its `src`), and its poster.
fn html5(page: &str, html: &str) -> (Vec<Format>, Option<String>) {
    let Some(video) = search(html, &[r"(?s)(<video\b.*?</video>)"]) else { return (Vec::new(), None) };
    let poster = search(&video, &[r#"<video\b[^>]*\bposter="([^"]+)""#]).map(|p| url_join(page, &html_unescape(&p)));
    let mut srcs = find_all(&video, r#"<source\b[^>]*\bsrc="([^"]+)""#);
    srcs.extend(search(&video, &[r#"<video\b[^>]*\bsrc="([^"]+)""#]));
    let mut out: Vec<Format> = Vec::new();
    for s in srcs {
        let u = url_join(page, &html_unescape(&s));
        if out.iter().any(|f| f.url == u) {
            continue;
        }
        let ext = url_ext(&u).unwrap_or_else(|| "mp4".into());
        let f = if ext == "m3u8" {
            Format::hls(&format!("hls-{}", out.len()), &u)
        } else {
            Format::http(&format!("http-{}", out.len()), &u, if ext == "m4v" { "mp4" } else { &ext })
        };
        out.push(f);
    }
    (out, poster)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (kind, slug) = parse(url).ok_or_else(|| ExtractError::unsupported(url))?;
    if kind == "album" {
        return album(http, url, &slug).await;
    }
    let (page, html) = http.get_text(url, &[]).await?;
    if html.contains("You must be logged in to view this video.") {
        return Err(ExtractError::login("EroProfile: this video is for signed-in members (use --cookies)"));
    }
    let id = search(&html, &[r"glbUpdViews\s*\('\d*','(\d+)'", r"p/report/video/(\d+)"]).unwrap_or_else(|| slug.clone());
    let (formats, poster) = html5(&page, &html);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("EroProfile: video not found"));
    }
    let title = search_html(&html, &[r"Title:</th><td>([^<]+)</td>", r"(?s)<h1[^>]*>(.+?)</h1>"]).unwrap_or_else(|| slug.clone());
    Ok(Extracted::Video(Media {
        id,
        title,
        extractor: "EroProfile".into(),
        webpage_url: page,
        thumbnail: poster,
        age_limit: Some(18),
        formats,
        ..Default::default()
    }))
}

fn album_links(html: &str, seen: &mut Vec<String>) -> Vec<Entry> {
    let mut out = Vec::new();
    for p in find_all(html, r#"href="[^"]*?(/m/videos/view/[^"]+)""#) {
        let u = format!("https://www.eroprofile.com{}", html_unescape(&p));
        if !seen.contains(&u) {
            seen.push(u.clone());
            out.push(Entry { url: u, ..Default::default() });
        }
    }
    out
}

async fn album(http: &Http, url: &str, slug: &str) -> Result<Extracted> {
    let (_, first) = http.get_text(url, &[]).await?;
    let title = search_html(&first, &[r"<title>Album: (.*) - EroProfile</title>"]).unwrap_or_else(|| slug.to_string());
    let mut seen = Vec::new();
    let mut entries = album_links(&first, &mut seen);
    let max_page = find_all(&first, &format!(r#"href="[^"]*?/m/videos/album/{}\?pnum=(\d+)""#, regex::escape(slug)))
        .iter()
        .filter_map(|n| n.parse::<u32>().ok())
        .max()
        .unwrap_or(1);
    for n in 2..=max_page {
        let (_, html) = http.get_text(&format!("https://www.eroprofile.com/m/videos/album/{slug}?pnum={n}"), &[]).await?;
        entries.extend(album_links(&html, &mut seen));
    }
    Ok(Extracted::Playlist(Playlist {
        id: slug.to_string(),
        title,
        extractor: "EroProfile:album".into(),
        webpage_url: url.to_string(),
        entries,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_sources() {
        assert_eq!(parse("http://www.eroprofile.com/m/videos/view/sexy-babe-softcore"), Some(("view".into(), "sexy-babe-softcore".into())));
        assert_eq!(parse("https://www.eroprofile.com/m/videos/album/BBW-2-893"), Some(("album".into(), "BBW-2-893".into())));
        assert!(parse("https://www.eroprofile.com/m/photos/view/x").is_none());
        let h = r#"<video id="v" poster="https://s.cdn/p.jpg?a=1&amp;b=2" controls>
<source src="https://l.cdn/videos/m/1017/10168669.m4v?validfrom=1&amp;hash=x" type="video/mp4"></video>"#;
        let (f, p) = html5("https://www.eroprofile.com/m/videos/view/x", h);
        assert_eq!(f.len(), 1);
        assert_eq!((f[0].url.as_str(), f[0].ext.as_str()), ("https://l.cdn/videos/m/1017/10168669.m4v?validfrom=1&hash=x", "mp4"));
        assert_eq!(p.as_deref(), Some("https://s.cdn/p.jpg?a=1&b=2"));
        let mut seen = Vec::new();
        assert_eq!(album_links(r#"<a href="https://www.eroprofile.com/m/videos/view/a">x</a><a href="/m/videos/view/a">"#, &mut seen).len(), 1);
    }
}
