//! ThisVid (`thisvid.com/videos/<slug>/`, `/embed/<id>/`), its members' video lists (`/members/<id>/...`) and
//! playlists (`/playlist/<id>/video/<slug>/`), as yt-dlp's ThisVid extractors. The video pages carry a KVS player,
//! whose flashvars give the files (yt-dlp hands these to its generic KVS reader). The site refuses a browser
//! User-Agent from a client that isn't one, so dx asks as `dx/<version>`.

use super::common::{clean_html, kvs_formats, media, rx, search, unescape};
use crate::extract::util::{meta, url_join};
use crate::extract::{Entry, ExtractError, Extracted, Http, Playlist, Result};

const UA: &str = concat!("dx/", env!("CARGO_PKG_VERSION"));
const MAX_PAGES: usize = 200;
const VIDEO_RE: &str = r"https?://(?:www\.)?thisvid\.com/(videos|embed)/([A-Za-z0-9-]+)";

#[derive(Debug, PartialEq)]
enum Kind {
    /// (embed?, id or slug)
    Video(bool, String),
    Member(String),
    /// (playlist id, video slug)
    Playlist(String, String),
}

fn kind(url: &str) -> Option<Kind> {
    if let Some(c) = rx(&format!("^{VIDEO_RE}")).captures(url) {
        return Some(Kind::Video(&c[1] == "embed", c[2].to_string()));
    }
    if let Some(c) = rx(r"^https?://thisvid\.com/members/(\d+)").captures(url) {
        return Some(Kind::Member(c[1].to_string()));
    }
    if let Some(c) = rx(r"^https?://thisvid\.com/playlist/(\d+)/video/([A-Za-z0-9-]+)").captures(url) {
        return Some(Kind::Playlist(c[1].to_string(), c[2].to_string()));
    }
    None
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

async fn get(http: &Http, url: &str) -> Result<(String, String)> {
    super::common::fetch(http, "ThisVid", url, &[("User-Agent", UA)]).await
}

async fn video(http: &Http, url: &str, embed: bool, slug: &str) -> Result<Extracted> {
    let (final_url, page) = get(http, url).await?;
    let (mut formats, vars) = kvs_formats(&page, &final_url);
    let mut info_page = page.clone();
    let mut webpage_url = final_url.clone();
    if embed {
        // The embed's player names the watch page, which has the rest of the details.
        if let Some(alt) = search(&page, &[&format!(r"video_alt_url\s*:\s+'({VIDEO_RE}/)',")]) {
            if alt != url {
                if let Ok((f, p)) = get(http, &alt).await {
                    if formats.is_empty() {
                        formats = kvs_formats(&p, &f).0;
                    }
                    info_page = p;
                    webpage_url = f;
                }
            }
        }
    }
    let holder = search(&info_page, &[r#"(?s)<div[^>]+class="[^"]*\bvideo-holder\b[^"]*"[^>]*>(.+?)</div>"#]).unwrap_or_default();
    if holder.contains(">This video is a private video") || info_page.contains(">This video is a private video") {
        let msg = clean_html(&holder);
        let msg = msg.split('\n').next().filter(|m| !m.is_empty()).unwrap_or("Private video").to_string();
        return Err(ExtractError::login(format!("ThisVid: {msg}")));
    }
    if formats.is_empty() {
        let t = search(&page, &[r"(?s)<title\b[^>]*?>(.+?)</title>"]).unwrap_or_default();
        return Err(ExtractError::unavailable(format!("ThisVid: no video here ({})", unescape(t.trim()))));
    }
    let title = search(&info_page, &[r"(?s)<title\b[^>]*?>(?:Video:\s+)?(.+?)(?:\s+-\s+ThisVid(?:\.com| tube))?</title>"])
        .map(|t| unescape(t.trim()))
        .ok_or_else(|| ExtractError::parse("ThisVid: no title"))?;
    let id = vars.get("video_id").cloned().unwrap_or_else(|| slug.to_string());
    let mut m = media("thisvid", &id, &title, &webpage_url);
    if let Some(c) = rx(r#"(?s)<span\b[^>]*>Added by:\s*</span><a\b[^>]+\bclass\s*=\s*["']author\b[^>]+\bhref\s*=\s*["']https://thisvid\.com/members/([0-9]+)/["'][^>]*>\s*([^<]*?)\s*</a>"#).captures(&info_page) {
        m.uploader_id = Some(c[1].to_string());
        m.uploader = Some(unescape(&c[2])).filter(|u| !u.is_empty());
    }
    m.description = meta(&info_page, &["description", "og:description"]).map(|d| unescape(&d));
    m.thumbnail = vars.get("preview_url").map(|p| url_join(&webpage_url, p));
    for f in &mut formats {
        f.http_headers.insert("User-Agent".into(), UA.into());
    }
    m.http_headers.insert("User-Agent".into(), UA.into());
    m.formats = formats;
    Ok(Extracted::Video(m))
}

/// The next page of a list: the `pagination-next` link, else (playlists) the path's page number plus one.
fn next_page(page: &str, page_url: &str, base: &str) -> Option<String> {
    let start = page.find("pagination-next")?;
    let block = &page[start..(start + 600).min(page.len())];
    if let Some(h) = search(block, &[r#"<a\b[^>]+\bhref\s*=\s*["']([^"'#][^"']*)"#]) {
        return Some(url_join(base, &h));
    }
    let mut u = url::Url::parse(page_url).ok()?;
    let path = u.path().trim_end_matches('/').to_string();
    let (head, last) = path.rsplit_once('/')?;
    let next = match last.parse::<u32>() {
        Ok(n) => format!("{head}/{}", n + 1),
        Err(_) => format!("{path}/2"),
    };
    u.set_path(&next);
    Some(u.to_string())
}

async fn list(http: &Http, url: &str, id: &str, playlist: bool) -> Result<Extracted> {
    let (final_url, first) = get(http, url).await?;
    let raw_title = meta(&first, &["og:title"])
        .or_else(|| search(&first, &[r"(?s)<title\b[^>]*>(.+?)</title"]))
        .map(|t| unescape(t.trim()))
        .unwrap_or_default();
    let mut title = rx(r"(?i)\s*\|\s*ThisVid\.com\s*$").replace(&raw_title, "").to_string();
    if playlist {
        // `the title - the title` => `the title`
        let n = title.chars().count();
        if n > 5 && n % 2 != 0 {
            let chars: Vec<char> = title.chars().collect();
            let mid = n / 2;
            if chars[mid] == '-' {
                let a: String = chars[..mid].iter().collect();
                let b: String = chars[mid + 1..].iter().collect();
                if !a.trim().is_empty() && a.trim() == b.trim() {
                    title = a.trim().to_string();
                }
            }
        }
    }
    let link = if playlist {
        rx(r#"<a\b[^>]+\bhref\s*=\s*["'](https?://thisvid\.com/playlist/\d+/video/([A-Za-z0-9-]+))\b[^>]+>"#)
    } else {
        rx(&format!(r#"<a\b[^>]+\bhref\s*=\s*["']({VIDEO_RE})\b[^>]+>"#))
    };
    let mut entries: Vec<Entry> = Vec::new();
    let (mut page_url, mut page) = (final_url.clone(), first);
    for _ in 0..MAX_PAGES {
        let before = entries.len();
        for c in link.captures_iter(&page) {
            let u = if playlist { url_join(&final_url, &format!("/videos/{}/", &c[2])) } else { c[1].to_string() };
            if !entries.iter().any(|e| e.url == u) {
                let t = search(&c[0], &[r#"\btitle\s*=\s*["']([^"']+)"#]).map(|t| unescape(&t));
                entries.push(Entry { url: u, title: t, ..Default::default() });
            }
        }
        if entries.len() == before {
            break;
        }
        let Some(next) = next_page(&page, &page_url, &final_url) else { break };
        if next == page_url {
            break;
        }
        match get(http, &next).await {
            Ok((u, p)) => {
                page_url = u;
                page = p;
            }
            Err(_) => break,
        }
    }
    Ok(Extracted::Playlist(Playlist {
        id: id.to_string(),
        title: if title.is_empty() { id.to_string() } else { title },
        extractor: "thisvid".into(),
        webpage_url: url.to_string(),
        entries,
        ..Default::default()
    }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Video(embed, slug) => video(http, url, embed, &slug).await,
        Kind::Member(id) => list(http, url, &id, false).await,
        Kind::Playlist(id, _) => list(http, url, &id, true).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds() {
        assert_eq!(kind("https://thisvid.com/videos/sitting-on-ball-tight-jeans/"), Some(Kind::Video(false, "sitting-on-ball-tight-jeans".into())));
        assert_eq!(kind("https://thisvid.com/embed/3533241/"), Some(Kind::Video(true, "3533241".into())));
        assert_eq!(kind("https://thisvid.com/members/2140501/favourite_videos/"), Some(Kind::Member("2140501".into())));
        assert_eq!(kind("https://thisvid.com/playlist/6615/video/big-italian-booty-28/"), Some(Kind::Playlist("6615".into(), "big-italian-booty-28".into())));
        assert!(kind("https://thisvid.com/categories/").is_none());
    }

    #[test]
    fn pages() {
        let p = r#"<li class="pagination-next"><a class="selective" href="/members/636468/public_videos/2/" ><i></i></a></li>"#;
        assert_eq!(
            next_page(p, "https://thisvid.com/members/636468/public_videos/", "https://thisvid.com/").as_deref(),
            Some("https://thisvid.com/members/636468/public_videos/2/")
        );
        let p = r##"<li class="pagination-next"><a href="#">"##;
        assert_eq!(
            next_page(p, "https://thisvid.com/playlist/6615/video/x/", "https://thisvid.com/").as_deref(),
            Some("https://thisvid.com/playlist/6615/video/x/2")
        );
        assert_eq!(
            next_page(p, "https://thisvid.com/playlist/6615/video/x/2", "https://thisvid.com/").as_deref(),
            Some("https://thisvid.com/playlist/6615/video/x/3")
        );
    }
}
