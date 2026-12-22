//! YouPorn (`youporn.com/watch/<id>/<slug>`, `/embed/<id>`; the site moves visitors to `you-porn.com`, which is
//! matched too) and its listings, as yt-dlp's YouPorn extractors: categories, channels, collections, porn tags,
//! pornstars and the browse lists (`/`, `/top_rated`, `/browse/time`, ...), each with its sort and filters, read
//! page by page (or only the `?page=N` asked for). A video's `playervars.mediaDefinitions` point at JSON lists of its
//! HLS and MP4 files.

use super::common::{aylo_formats, clean_html, fetch_age, ld_video, media, merge_ld, rx, search, search_clean, unescape};
use crate::extract::util::{json_after_re, jstr, meta, url_join};
use crate::extract::{Entry, ExtractError, Extracted, Http, Playlist, Result};

const HOST: &str = r"^https?://(?:www\.)?you-?porn\.com/";
const AGE: &str = "age_verified=1";
const MAX_PAGES: usize = 200;

#[derive(Debug, PartialEq)]
enum Kind {
    Video(String),
    /// (type, id, sort): `type` is None for the browse lists.
    List(Option<&'static str>, Option<String>, Option<String>),
}

fn kind(url: &str) -> Option<Kind> {
    let path = |p: &str| rx(&format!("{HOST}{p}")).captures(url);
    if let Some(c) = path(r"(?:watch|embed)/(\d+)(?:/[^/?#&]+)?/?(?:[#?]|$)") {
        return Some(Kind::Video(c[1].to_string()));
    }
    let lists: [(&'static str, &str); 5] = [
        ("category", r"category/([^/?#&]+)(?:/(popular|views|rating|time|duration))?/?(?:[#?]|$)"),
        ("channel", r"channel/([^/?#&]+)(?:/(rating|views|duration))?/?(?:[#?]|$)"),
        ("collection", r"collections/videos/(\d+)(?:/(rating|views|time|duration))?/?(?:[#?]|$)"),
        ("tag", r"porntags/([^/?#&]+)(?:/(views|rating|time|duration))?/?(?:[#?]|$)"),
        ("pornstar", r"pornstar/([^/?#&]+)(?:/(rating|views|duration))?/?(?:[#?]|$)"),
    ];
    for (t, p) in lists {
        if let Some(c) = path(p) {
            return Some(Kind::List(Some(t), Some(c[1].to_string()), c.get(2).map(|m| m.as_str().to_string())));
        }
    }
    if let Some(c) = path(r"browse/(duration|rating|time|views)(?:[/#?]|$)") {
        return Some(Kind::List(None, Some("browse".into()), Some(c[1].to_string())));
    }
    if let Some(c) = path(r"(most_favou?rited|most_viewed|recommended|top_rated)?(?:[/#?]|$)") {
        return Some(Kind::List(None, None, c.get(1).map(|m| m.as_str().to_string())));
    }
    None
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

async fn video(http: &Http, id: &str) -> Result<Extracted> {
    let url = format!("https://www.youporn.com/watch/{id}");
    let (final_url, page) = fetch_age(http, "YouPorn", &url, AGE, &[]).await?;
    if page.contains("Down for Maintenance") && !page.contains("watch-container") {
        return Err(ExtractError::new("HTTP_STATUS", "YouPorn answered with its maintenance page; try again later"));
    }
    if !rx(r#"<div\s[^>]*\bid\s*=\s*["']?watch-container\b"#).is_match(&page) {
        let msg = search_clean(&page, &[r#"(?s)<div[^>]+id=["']mainContent["'][^>]*>(.+?)</div>"#]).unwrap_or_default();
        let msg = msg.split("  ").next().unwrap_or("").trim().to_string();
        return Err(ExtractError::unavailable(if msg.is_empty() { "YouPorn: video unavailable".into() } else { format!("YouPorn says: {msg}") }));
    }
    let vars = json_after_re(&page, &rx(r"\bplayervars\s*:\s*")).ok_or_else(|| ExtractError::parse("YouPorn: no player data"))?;
    let formats = aylo_formats(http, &vars["mediaDefinitions"], &final_url, &[("Referer", &final_url)]).await;
    if formats.is_empty() {
        return Err(ExtractError::unavailable("YouPorn: the video has no files"));
    }
    let title = search_clean(&page, &[r#"(?s)<div[^>]+class=["']watchVideoTitle[^>]+>(.+?)</div>"#])
        .or_else(|| meta(&page, &["og:title", "title"]))
        .map(|t| unescape(&t))
        .ok_or_else(|| ExtractError::parse("YouPorn: no title"))?;
    let mut m = media("youporn", id, &title, &final_url);
    m.description = search_clean(&page, &[r#"(?s)<div[^>]+\bid=["']description["'][^>]*>(.+?)</div>"#])
        .or_else(|| meta(&page, &["og:description"]).map(|d| unescape(&d)))
        .filter(|d| !d.starts_with(&format!("Watch {title} online")));
    m.thumbnail = search(&page, &[r#"(?:imageurl\s*=|poster\s*:)\s*["']([^"']+)"#]).or_else(|| jstr(&vars, &["image_url"]));
    m.duration = vars["duration"]
        .as_f64()
        .or_else(|| vars["duration"].as_str().and_then(|d| d.parse().ok()))
        .or_else(|| vars["video_duration"].as_str().and_then(|d| d.parse().ok()))
        .or_else(|| meta(&page, &["video:duration"]).and_then(|d| d.parse().ok()));
    m.uploader = search_clean(&page, &[r#"(?s)<div[^>]+class=["']submitByLink["'][^>]*>(.+?)</div>"#]);
    m.tags = search(&page, &[r#"(?s)Tags:.*?</div>\s*<div[^>]+class=["']tagBoxContent["'][^>]*>(.+?)</div>"#])
        .map(|b| rx(r"<a[^>]+href=[^>]+>([^<]+)").captures_iter(&b).map(|c| clean_html(&c[1])).collect())
        .unwrap_or_default();
    if let Some(ld) = ld_video(&page) {
        merge_ld(&mut m, &ld);
        if m.description.as_deref().is_some_and(|d| d.starts_with(&format!("Watch {title} online"))) {
            m.description = None;
        }
    }
    // The CDN refuses its file links without the page as Referer.
    m.http_headers.insert("Referer".into(), final_url.clone());
    m.formats = formats;
    Ok(Extracted::Video(m))
}

/// The videos a listing page links to.
fn page_entries(page: &str, base: &str) -> Vec<Entry> {
    let mut out: Vec<Entry> = Vec::new();
    let re = rx(r#"(?s)<a\s[^>]*?href=["'](/watch/(\d+)/[^"']*)["'][^>]*?class=["'][^"']*\bvideo-title\b[^"']*["'][^>]*>(.*?)</a>"#);
    for c in re.captures_iter(page) {
        let id = c[2].to_string();
        if out.iter().any(|e| e.id.as_deref() == Some(&id)) {
            continue;
        }
        let title = clean_html(&c[3]);
        out.push(Entry {
            url: url_join(base, &c[1]),
            id: Some(id),
            title: (!title.is_empty()).then_some(title),
            ..Default::default()
        });
    }
    out
}

fn next_url(page: &str, base: &str) -> Option<String> {
    let start = page.find(r#"id="next""#)?;
    let block = &page[start..(start + 2000).min(page.len())];
    search(block, &[r#"<a [^>]*?\bhref\s*=\s*["']([^"']+)["']"#]).map(|h| url_join(base, &h))
}

fn slug_title(t: Option<&str>, slug: &str) -> String {
    match t {
        Some("channel" | "pornstar") => {
            // Python's str.title(): a letter after a non-letter is capitalised, the rest lowered.
            let mut prev_alpha = false;
            slug.replace('_', " ")
                .chars()
                .map(|c| {
                    let out: String = if prev_alpha { c.to_lowercase().collect() } else { c.to_uppercase().collect() };
                    prev_alpha = c.is_alphabetic();
                    out
                })
                .collect()
        }
        None if slug == "browse" => "YouPorn".into(),
        _ => slug.replace(['_', '-'], " "),
    }
}

async fn list(http: &Http, url: &str, t: Option<&'static str>, id: Option<String>, sort: Option<String>) -> Result<Extracted> {
    let qs: Vec<(String, String)> = url::Url::parse(url)
        .map(|u| u.query_pairs().map(|(k, v)| (k.into_owned(), v.into_owned())).filter(|(_, v)| !v.is_empty()).collect())
        .unwrap_or_default();
    let mut qs_sorted: std::collections::BTreeMap<String, String> = std::collections::BTreeMap::new();
    for (k, v) in &qs {
        qs_sorted.insert(k.clone(), v.clone());
    }
    let base_id = id.clone().unwrap_or_else(|| "YouPorn".into());
    let mut title = slug_title(t, &base_id);
    if let Some(t) = t {
        let mut c = t.chars();
        title = format!("{}{} {title}", c.next().map(|f| f.to_uppercase().to_string()).unwrap_or_default(), c.as_str());
    }
    let mut ids = vec![base_id.to_lowercase()];
    match &sort {
        None => title.push_str(" videos"),
        Some(s) => {
            title = format!("{title} videos by {}", s.replace(['_', '-'], " "));
            ids.push(s.clone());
        }
    }
    if !qs_sorted.is_empty() {
        let filters: Vec<String> = qs_sorted.iter().map(|(k, v)| format!("{k}={v}")).collect();
        title.push_str(&format!(" ({})", filters.join(",")));
        ids.extend(filters);
    }
    let pl_id = ids.join("/");
    let one_page = qs_sorted.get("page").and_then(|p| p.parse::<u32>().ok()).is_some();

    let mut entries: Vec<Entry> = Vec::new();
    let mut page_url = url.split('#').next().unwrap_or(url).to_string();
    let mut uploader = None;
    let mut limit: Option<usize> = None;
    for n in 0..MAX_PAGES {
        let (final_url, page) = match fetch_age(http, "YouPorn", &page_url, AGE, &[]).await {
            Ok(p) => p,
            Err(e) if n > 0 => {
                tracing::debug!("youporn: page {} failed: {e}", n + 1);
                break;
            }
            Err(e) => return Err(e),
        };
        if n == 0 && t == Some("collection") {
            // `<h4>Collection: Sexy Lips</h4> ... <p class="collection-videos-count">51</p> ... From: <a ...>name</a>`
            if let Some(name) = search_clean(&page, &[r"(?s)<h\d[^>]*>\s*Collection:\s*(.+?)</h\d>"]) {
                title = title.replacen(&base_id, &name, 1);
            }
            uploader = search_clean(&page, &[r#"(?s)class="collectionBy"[^>]*>\s*From:\s*<a[^>]*>([^<]+)</a>"#]);
            limit = search(&page, &[r#"collection-videos-count"[^>]*>\s*([\d,]+)"#]).and_then(|c| super::common::str_to_int(&c)).map(|c| c as usize);
        }
        let before = entries.len();
        for e in page_entries(&page, &final_url) {
            if !entries.iter().any(|x| x.id == e.id) {
                entries.push(e);
            }
        }
        // A page past the end repeats what came before (or shows suggestions): stop there.
        if one_page || entries.len() == before || limit.is_some_and(|l| entries.len() >= l) {
            break;
        }
        match next_url(&page, &final_url) {
            Some(next) if next != page_url && next != final_url => page_url = next,
            _ => break,
        }
    }
    Ok(Extracted::Playlist(Playlist {
        id: pl_id,
        title,
        extractor: "youporn".into(),
        webpage_url: url.to_string(),
        uploader,
        entries,
    }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Video(id) => video(http, &id).await,
        Kind::List(t, id, sort) => list(http, url, t, id, sort).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds() {
        assert_eq!(kind("http://www.youporn.com/watch/505835/sex-ed-is-it-safe-to-masturbate-daily/"), Some(Kind::Video("505835".into())));
        assert_eq!(kind("http://www.youporn.com/watch/561726/big-tits/?from=related3&al=2"), Some(Kind::Video("561726".into())));
        assert_eq!(kind("https://www.youporn.com/embed/505835/sex-ed/"), Some(Kind::Video("505835".into())));
        assert_eq!(kind("http://www.youporn.com/watch/505835"), Some(Kind::Video("505835".into())));
        assert_eq!(kind("https://www.you-porn.com/watch/16290308/tinderspecial-trailer1/"), Some(Kind::Video("16290308".into())));
        assert_eq!(
            kind("https://www.youporn.com/category/popular-with-women/duration/?min_minutes=10"),
            Some(Kind::List(Some("category"), Some("popular-with-women".into()), Some("duration".into())))
        );
        assert_eq!(kind("https://www.youporn.com/channel/x-feeds/"), Some(Kind::List(Some("channel"), Some("x-feeds".into()), None)));
        assert_eq!(
            kind("https://www.youporn.com/collections/videos/33044251/time?page=1"),
            Some(Kind::List(Some("collection"), Some("33044251".into()), Some("time".into())))
        );
        assert_eq!(kind("https://www.youporn.com/porntags/austrian"), Some(Kind::List(Some("tag"), Some("austrian".into()), None)));
        assert_eq!(kind("https://www.youporn.com/pornstar/daynia/?page=1"), Some(Kind::List(Some("pornstar"), Some("daynia".into()), None)));
        assert_eq!(kind("https://www.youporn.com/"), Some(Kind::List(None, None, None)));
        assert_eq!(kind("https://www.youporn.com/top_rated"), Some(Kind::List(None, None, Some("top_rated".into()))));
        assert_eq!(kind("https://www.youporn.com/browse/time"), Some(Kind::List(None, Some("browse".into()), Some("time".into()))));
        assert_eq!(kind("https://www.youporn.com/most_favorited/?res=VR&max_minutes=2"), Some(Kind::List(None, None, Some("most_favorited".into()))));
        assert!(kind("https://www.youporn.com/login/").is_none());
    }

    #[test]
    fn listing() {
        let page = r#"<a href="/watch/294520251/" class="video-title-text tm_video_title "
              >
          <span>Anal &amp; more</span>
        </a><div id="next"><div class="prev-next"><a href="/channel/x-feeds/?page=2" data-page-number='/channel/x-feeds/'>"#;
        let e = page_entries(page, "https://www.you-porn.com/channel/x-feeds/");
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].url, "https://www.you-porn.com/watch/294520251/");
        assert_eq!(e[0].title.as_deref(), Some("Anal & more"));
        assert_eq!(next_url(page, "https://www.you-porn.com/channel/x-feeds/").as_deref(), Some("https://www.you-porn.com/channel/x-feeds/?page=2"));
        assert_eq!(slug_title(Some("channel"), "x-feeds"), "X-Feeds");
        assert_eq!(slug_title(Some("category"), "popular-with-women"), "popular with women");
    }
}
