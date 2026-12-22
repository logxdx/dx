//! Pornhub (`pornhub.com|net|org`, `pornhubpremium.com`, the onion mirror, Thumbzilla), as yt-dlp's PornHub
//! extractors: a video page (`view_video.php?viewkey=`, `video/show?viewkey=`, `embed/<id>`) carries its files in
//! `flashvars_<n>.mediaDefinitions`; users, channels, models and pornstars, `.../videos/upload`, `playlist/<id>` and
//! any other listing page (categories, search, `/video`, `/hd`) are paged lists of videos. The site's age gate is
//! answered with the cookies its own "I am 18" button sets, as yt-dlp does; its JavaScript challenge page is not.

use super::common::{clean_html, cookies_with, height_of, media, merge_ld, ld_video, rx, search, search_clean, str_to_int, unescape};
use crate::extract::util::{host as host_of, jnum, jstr, json_after_re, meta, query_param};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Playlist, Result, Subtitle};
use serde_json::Value;
use std::collections::HashMap;

const HOST_RE: &str = r"(?:(pornhub(?:premium)?\.(?:com|net|org))|pornhubvybmsymdol4iibwgwtkpwmeyd6luq2gxajgjzfjvotyt5zhyd\.onion)";
const AGE: &str = "age_verified=1; accessAgeDisclaimerPH=1; accessAgeDisclaimerUK=1; accessPH=1";
/// A listing is read up to this many pages.
const MAX_PAGES: u32 = 200;

#[derive(Debug, PartialEq)]
enum Kind {
    /// (host, id)
    Video(String, String),
    /// A user/channel/model/pornstar page: its `/videos` list. (host, base url, id)
    User(String, String, String),
    /// `.../videos/upload`. (host, id)
    Upload(String, String),
    /// (host, base url, id)
    Playlist(String, String, String),
    /// Any other listing. (host, id path)
    Paged(String, String),
}

fn kind(url: &str) -> Option<Kind> {
    let host = |c: &regex::Captures, i: usize| c.get(i).map(|m| m.as_str().to_string()).unwrap_or_else(|| "pornhub.com".into());
    let v = rx(&format!(r"^https?://(?:(?:[a-zA-Z0-9.-]+\.)?{HOST_RE}/(?:(?:view_video\.php|video/show)\?viewkey=|embed/)|(?:www\.)?thumbzilla\.com/video/)([\da-z]+)"));
    if let Some(c) = v.captures(url) {
        return Some(Kind::Video(host(&c, 1), c[2].to_string()));
    }
    let up = rx(&format!(r"^(https?://(?:[^/]+\.)?{HOST_RE}/(?:(?:user|channel)s|model|pornstar)/([^/]+)/videos/upload)"));
    if let Some(c) = up.captures(url) {
        return Some(Kind::Upload(host(&c, 2), c[3].to_string()));
    }
    let user = rx(&format!(r"^(https?://(?:[a-zA-Z0-9.-]+\.)?{HOST_RE}/(?:(?:user|channel)s|model|pornstar)/([^/?#&]+))(?:[?#&]|/videos\b|/|$)"));
    if let Some(c) = user.captures(url) {
        let rest = &url[c.get(1).unwrap().end()..];
        // `<user>/videos...` is a listing of its own (PornHubPagedVideoList); `<user>/<other>` and `<user>` the user.
        if !rest.starts_with("/videos") {
            return Some(Kind::User(host(&c, 2), c[1].to_string(), c[3].to_string()));
        }
    }
    let pl = rx(&format!(r"^(https?://(?:[^/]+\.)?{HOST_RE}/playlist/([^/?#&]+))"));
    if let Some(c) = pl.captures(url) {
        return Some(Kind::Playlist(host(&c, 2), c[1].to_string(), c[3].to_string()));
    }
    let paged = rx(&format!(r"^https?://(?:[^/]+\.)?{HOST_RE}/((?:[^/?#]+/)*[^/?#&]+)"));
    if let Some(c) = paged.captures(url) {
        let id = c[2].to_string();
        if !id.starts_with("playlist/") && id != "playlist" {
            return Some(Kind::Paged(host(&c, 1), id));
        }
    }
    None
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn headers_for(host: &str) -> [(String, String); 2] {
    [("Origin".into(), format!("https://www.{host}")), ("Referer".into(), format!("https://www.{host}/"))]
}

/// GET with the age-gate cookies (and `extra` ones). The site may move the visitor to a sister domain
/// (`pornhub.org`), which drops the cookies on the way; the page is then asked of that domain directly.
async fn get(http: &Http, url: &str, extra: &str) -> Result<(String, String)> {
    let (final_url, page) = super::common::fetch_age(http, "Pornhub", url, &format!("{AGE}{extra}"), &[]).await?;
    if [r#"<body\b[^>]+\bonload=["']go\(\)"#, r#"document\.cookie\s*=\s*["']RNKEY="#, r"document\.location\.reload\(true\)"]
        .iter()
        .any(|p| rx(p).is_match(&page))
    {
        return Err(ExtractError::blocked("Pornhub"));
    }
    Ok((final_url, page))
}

/// The host part (`pornhub.org`) a page ended up on.
fn site_host(final_url: &str, fallback: &str) -> String {
    let h = host_of(final_url);
    if h.is_empty() {
        fallback.to_string()
    } else {
        h
    }
}

/// `var a = "x" + "y"; var b = a + "z";` as a map (yt-dlp's `extract_js_vars`).
fn js_vars(assignments: &str) -> HashMap<String, String> {
    let mut vars: HashMap<String, String> = HashMap::new();
    for assn in assignments.split(';') {
        let assn = rx(r"var\s+").replace_all(assn.trim(), "").to_string();
        let Some((name, value)) = assn.split_once('=') else { continue };
        let value = rx(r"/\*(?s:.*?)\*/").replace_all(value, "").to_string();
        let mut out = String::new();
        for part in value.split('+') {
            let p = part.trim();
            if let Some(v) = vars.get(p) {
                out.push_str(v);
            } else {
                let unq = p
                    .strip_prefix('"')
                    .and_then(|s| s.strip_suffix('"'))
                    .or_else(|| p.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
                    .unwrap_or(p);
                out.push_str(unq);
            }
        }
        vars.insert(name.trim().to_string(), out);
    }
    vars
}

fn add_format(formats: &mut Vec<Format>, host: &str, url: &str, height: Option<u32>) {
    let [(ok, ov), (rk, rv)] = headers_for(host);
    let ext = crate::extract::util::url_ext(url).unwrap_or_default();
    let f = if ext == "mpd" {
        Format::dash("dash", url)
    } else if ext == "m3u8" {
        Format::hls(&height.map(|h| format!("hls-{h}p")).unwrap_or_else(|| "hls".into()), url)
    } else {
        let height = height.or_else(|| search(url, &[r"(\d+)[pP]?_\d+[kK]"]).and_then(|h| h.parse().ok()));
        let mut f = Format::http(&height.map(|h| format!("{h}p")).unwrap_or_else(|| "mp4".into()), url, "mp4");
        f.height = height;
        f
    };
    formats.push(f.header(&ok, &ov).header(&rk, &rv));
}

async fn video(http: &Http, host: &str, id: &str) -> Result<Extracted> {
    let (final_url, page) = get(http, &format!("https://www.{host}/view_video.php?viewkey={id}"), "; platform=pc").await?;
    if query_param(&final_url, "viewkey").as_deref() != Some(id) {
        return Err(ExtractError::unavailable("Pornhub: redirected away; the video may be deleted or need a login"));
    }
    let host = site_host(&final_url, host).trim_start_matches("www.").to_string();
    if let Some(msg) = search_clean(
        &page,
        &[
            r#"(?s)<div[^>]+class="[^"]*\b(?:removed|userMessageSection)\b[^"]*"[^>]*>(.+?)</div>"#,
            r#"(?s)<section[^>]+class=["']noVideo["'][^>]*>(.+?)</section>"#,
        ],
    ) {
        return Err(ExtractError::unavailable(format!("Pornhub said: {msg}")));
    }
    if rx(r#"class=["']geoBlocked["']|>\s*This content is unavailable in your country"#).is_match(&page) {
        return Err(ExtractError::new("GEO_BLOCKED", "Pornhub: this video is not available in your country"));
    }
    let title = meta(&page, &["twitter:title"])
        .or_else(|| {
            search_clean(
                &page,
                &[r#"(?s)<h1[^>]+class=["']title["'][^>]*>(.+?)</h1>"#, r#"<div[^>]+data-video-title="([^"]+)""#, r#"shareTitle["']\s*[=:]\s*["']([^"']+)"#],
            )
        })
        .map(|t| unescape(&t))
        .ok_or_else(|| ExtractError::parse("Pornhub: no title"))?;

    let mut urls: Vec<(String, Option<u32>)> = Vec::new();
    let push = |urls: &mut Vec<(String, Option<u32>)>, u: &str, h: Option<u32>| {
        if u.starts_with("http") && !urls.iter().any(|(x, _)| x == u) {
            urls.push((u.to_string(), h));
        }
    };
    let flashvars = json_after_re(&page, &rx(r"var\s+flashvars_\d+\s*=\s*")).unwrap_or(Value::Null);
    for d in flashvars["mediaDefinitions"].as_array().into_iter().flatten() {
        if let Some(u) = d["videoUrl"].as_str() {
            let q = jnum(d, &["quality"]).map(|q| q as u32).or_else(|| d["quality"].as_str().and_then(|q| q.parse().ok()));
            push(&mut urls, u, q);
        }
    }
    if urls.is_empty() {
        if let Some(assn) = search(&page, &[r"(var\s+(?:media|quality|qualityItems)_.+)"]) {
            for (k, v) in js_vars(&assn) {
                if k.starts_with("qualityItems") {
                    if let Ok(Value::Array(items)) = serde_json::from_str::<Value>(&v) {
                        for it in items {
                            if let Some(u) = it["url"].as_str() {
                                push(&mut urls, u, None);
                            }
                        }
                    }
                } else if k.starts_with("media") || k.starts_with("quality") {
                    push(&mut urls, &v, None);
                }
            }
        }
        if urls.is_empty() && rx(r#"<[^>]+\bid=["']lockedPlayer"#).is_match(&page) {
            return Err(ExtractError::unavailable(format!("Pornhub: video {id} is locked")));
        }
    }
    if urls.is_empty() {
        let (_, tv) = get(http, &format!("https://www.{host}/view_video.php?viewkey={id}"), "; platform=tv").await?;
        if let Some(assn) = search(&tv, &[r"(?s)(var.+?mediastring.+?)</script>"]) {
            if let Some(u) = js_vars(&assn).get("mediastring") {
                push(&mut urls, u, None);
            }
        }
    }
    for c in rx(r#"<a[^>]+\bclass=["']downloadBtn\b[^>]+\bhref=["']([^"']+)"#).captures_iter(&page) {
        push(&mut urls, &c[1], None);
    }

    let mut formats = Vec::new();
    let mut upload_date = None;
    let cookie = cookies_with(http, &format!("https://www.{host}/"), AGE);
    for (u, h) in &urls {
        if upload_date.is_none() {
            upload_date = search(u, &[r"/(\d{6}/\d{2})/"]).map(|d| d.replace('/', ""));
        }
        if u.contains("/video/get_media") {
            let [(ok, ov), (rk, rv)] = headers_for(&host);
            let list = http.get_json(u, &[("Cookie", &cookie), (&ok, &ov), (&rk, &rv)]).await.unwrap_or(Value::Null);
            for m in list.as_array().into_iter().flatten() {
                if let Some(vu) = m["videoUrl"].as_str().filter(|v| v.starts_with("http")) {
                    let q = jnum(m, &["quality"]).map(|q| q as u32).or_else(|| m["quality"].as_str().and_then(|q| q.parse().ok()));
                    add_format(&mut formats, &host, vu, q);
                }
            }
            continue;
        }
        add_format(&mut formats, &host, u, *h);
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Pornhub: the page has no video files"));
    }

    let model = json_after_re(&page, &rx(r"var\s+MODEL_PROFILE\s*=\s*")).unwrap_or(Value::Null);
    let mut m = media("pornhub", id, &title, &format!("https://www.{host}/view_video.php?viewkey={id}"));
    m.uploader = search_clean(
        &page,
        &[
            r#"(?s)From:&nbsp;.+?<(?:a\b[^>]+\bhref=["']/(?:(?:user|channel)s|model|pornstar)/|span\b[^>]+\bclass=["']username)[^>]+>(.+?)<"#,
            r#"<a[^>]+data-label=["'](?:channel|username|model|pornstar)["'][^>]*>([^<]+)<"#,
        ],
    )
    .or_else(|| jstr(&model, &["username"]));
    m.uploader_id = jstr(&model, &["modelProfileLink"]).map(|l| l.trim_start_matches("/model/").to_string());
    m.upload_date = upload_date.filter(|d| d.len() == 8);
    m.thumbnail = jstr(&flashvars, &["image_url"]);
    m.duration = jnum(&flashvars, &["video_duration"]).or_else(|| flashvars["video_duration"].as_str().and_then(|d| d.parse().ok()));
    m.view_count = search(&page, &[r#"<span class="count">([\d,\.]+)</span> [Vv]iews"#]).and_then(|v| str_to_int(&v));
    m.like_count = search(&page, &[r#"<span[^>]+\bclass="votesUp"[^>]*>([\d,\.]+)</span>"#, r#"<span[^>]+\bclass=["']votesUp["'][^>]*\bdata-rating=["'](\d+)"#])
        .and_then(|v| str_to_int(&v));
    m.tags = rx(r#"<a[^>]+data-label=["']tag["'][^>]*>(.*?)</a>"#).captures_iter(&page).map(|c| clean_html(&c[1])).filter(|t| !t.is_empty()).collect();
    if let Some(sub) = jstr(&flashvars, &["closedCaptionsFile"]).filter(|s| s.starts_with("http")) {
        m.subtitles.insert("en".into(), vec![Subtitle { url: sub, ext: "srt".into(), name: None }]);
    }
    if let Some(ld) = ld_video(&page) {
        let keep_upload = m.upload_date.clone();
        merge_ld(&mut m, &ld);
        // The JSON-LD description is the site's boilerplate.
        m.description = None;
        if keep_upload.is_some() {
            m.upload_date = keep_upload;
        }
    }
    for (k, v) in headers_for(&host) {
        m.http_headers.insert(k, v);
    }
    m.formats = formats;
    Ok(Extracted::Video(m))
}

/// The videos a listing page links to (in its main container, not the header menus).
fn page_entries(page: &str, host: &str) -> Vec<Entry> {
    let container = rx(r#"(?s)<div[^>]+class=["']container.+"#).find(page).map(|m| m.as_str()).unwrap_or(page);
    let mut out: Vec<Entry> = Vec::new();
    for c in rx(r#"href="/?(view_video\.php\?[^"]*\bviewkey=([\da-z]+)[^"]*)"[^>]*\s+title="([^"]+)""#).captures_iter(container) {
        let id = c[2].to_string();
        if out.iter().any(|e| e.id.as_deref() == Some(&id)) {
            continue;
        }
        out.push(Entry {
            url: format!("https://www.{host}/view_video.php?viewkey={id}"),
            id: Some(id),
            title: Some(unescape(&c[3])),
            ..Default::default()
        });
    }
    out
}

fn has_more(page: &str) -> bool {
    rx(r#"<li[^>]+\bclass=["']page_next|<link[^>]+\brel=["']next|<button[^>]+\bid=["']moreDataBtn"#).is_match(page)
}

fn with_page(url: &str, n: u32) -> String {
    let Ok(mut u) = url::Url::parse(url) else { return url.to_string() };
    let pairs: Vec<(String, String)> = u.query_pairs().filter(|(k, _)| k != "page").map(|(k, v)| (k.into_owned(), v.into_owned())).collect();
    u.query_pairs_mut().clear().extend_pairs(pairs).append_pair("page", &n.to_string());
    u.set_fragment(None);
    u.to_string()
}

async fn paged(http: &Http, url: &str, host: &str, id: &str) -> Result<Extracted> {
    let fixed = query_param(url, "page").and_then(|p| p.parse::<u32>().ok());
    let first = fixed.unwrap_or(1);
    let mut base = url.split('#').next().unwrap_or(url).to_string();
    let mut host = host.to_string();
    let mut entries: Vec<Entry> = Vec::new();
    for n in first..first + if fixed.is_some() { 1 } else { MAX_PAGES } {
        let page = match get(http, &with_page(&base, n), "").await {
            Ok((f, p)) => {
                // A listing that no longer exists sends the visitor to a general one (`/pornstars`).
                let path = |u: &str| url::Url::parse(u).map(|u| u.path().trim_end_matches('/').to_string()).unwrap_or_default();
                if n == first && path(&f) != path(&base) {
                    return Err(ExtractError::unavailable(format!("Pornhub: {id} redirects to {}; it may have been removed", path(&f))));
                }
                host = site_host(&f, &host).trim_start_matches("www.").to_string();
                p
            }
            // Some listings exist only without `/videos` (premium pornstars).
            Err(e) if e.code == "NOT_FOUND" && n == first && base.contains("/videos") => {
                base = base.replacen("/videos", "", 1);
                let (f, p) = get(http, &with_page(&base, n), "").await?;
                host = site_host(&f, &host).trim_start_matches("www.").to_string();
                p
            }
            Err(e) if e.code == "NOT_FOUND" && n != first => break,
            Err(e) => return Err(e),
        };
        let found = page_entries(&page, &host);
        if found.is_empty() {
            break;
        }
        for e in found {
            if !entries.iter().any(|x| x.id == e.id) {
                entries.push(e);
            }
        }
        if !has_more(&page) {
            break;
        }
    }
    Ok(Extracted::Playlist(Playlist {
        id: id.to_string(),
        title: id.to_string(),
        extractor: "pornhub".into(),
        webpage_url: url.to_string(),
        entries,
        ..Default::default()
    }))
}

async fn playlist(http: &Http, url: &str, host: &str, id: &str) -> Result<Extracted> {
    let (final_url, _) = get(http, url, "").await?;
    let host = site_host(&final_url, host).trim_start_matches("www.").to_string();
    // The page's token is good for the session cookie the same answer sets, which the later chunks must carry.
    let age = cookies_with(http, &final_url, AGE);
    let (_, page, session) = http.get_with_cookies(&final_url, &[("Cookie", &age)]).await?;
    let cookie = std::iter::once(age).chain(session).collect::<Vec<_>>().join("; ");
    let pid = search(&page, &[r#"var\s+playlistId\s*=\s*"([^"]+)""#]).ok_or_else(|| ExtractError::parse("Pornhub: no playlist id"))?;
    let count: f64 = search(&page, &[r"\bitemsCount\s*=\s*([0-9]+)\s*\|\|"]).and_then(|c| c.parse().ok()).unwrap_or(0.0);
    let token = search(&page, &[r#"var\s+token\s*=\s*"([^"]+)""#]).unwrap_or_default();
    let pages = (((count - 36.0) / 40.0).ceil() as i64 + 1).clamp(1, MAX_PAGES as i64) as u32;
    let title = meta(&page, &["og:title", "twitter:title"])
        .or_else(|| search_clean(&page, &[r#"(?s)<h1[^>]*class="[^"]*playlistTitle[^"]*"[^>]*>(.+?)</h1>"#]))
        .map(|t| unescape(&t))
        .unwrap_or_else(|| id.to_string());
    let mut entries = page_entries(&page, &host);
    for n in 2..=pages {
        let u = format!("https://www.{host}/playlist/viewChunked?id={}&page={n}&token={}", crate::extract::util::enc(&pid), crate::extract::util::enc(&token));
        let (_, chunk) = http.get_text(&u, &[("Cookie", &cookie), ("Referer", &final_url)]).await?;
        let found = page_entries(&chunk, &host);
        if found.is_empty() {
            break;
        }
        for e in found {
            if !entries.iter().any(|x| x.id == e.id) {
                entries.push(e);
            }
        }
    }
    Ok(Extracted::Playlist(Playlist {
        id: id.to_string(),
        title,
        extractor: "pornhub".into(),
        webpage_url: url.to_string(),
        entries,
        ..Default::default()
    }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Video(host, id) => video(http, &host, &id).await,
        Kind::User(host, base, id) => {
            let mut videos = format!("{base}/videos");
            if let Some(p) = query_param(url, "page") {
                videos = format!("{videos}?page={}", crate::extract::util::enc(&p));
            }
            paged(http, &videos, &host, &id).await
        }
        Kind::Upload(host, id) => paged(http, url, &host, &id).await,
        Kind::Playlist(host, base, id) => playlist(http, &base, &host, &id).await,
        Kind::Paged(host, id) => paged(http, url, &host, &id).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds() {
        assert_eq!(kind("http://www.pornhub.com/view_video.php?viewkey=648719015"), Some(Kind::Video("pornhub.com".into(), "648719015".into())));
        assert_eq!(kind("https://www.thumbzilla.com/video/ph56c6114abd99a/horny"), Some(Kind::Video("pornhub.com".into(), "ph56c6114abd99a".into())));
        assert_eq!(kind("https://www.pornhubpremium.com/view_video.php?viewkey=ph5e4acdae54a82"), Some(Kind::Video("pornhubpremium.com".into(), "ph5e4acdae54a82".into())));
        assert!(matches!(kind("http://www.pornhub.com/video/show?viewkey=648719015"), Some(Kind::Video(..))));
        assert!(matches!(kind("https://www.pornhub.org/embed/ph5a9813bfa7156"), Some(Kind::Video(..))));
        assert!(matches!(
            kind("http://pornhubvybmsymdol4iibwgwtkpwmeyd6luq2gxajgjzfjvotyt5zhyd.onion/view_video.php?viewkey=ph5a9813bfa7156"),
            Some(Kind::Video(..))
        ));
        assert_eq!(
            kind("https://www.pornhub.com/model/zoe_ph?abc=1"),
            Some(Kind::User("pornhub.com".into(), "https://www.pornhub.com/model/zoe_ph".into(), "zoe_ph".into()))
        );
        assert!(matches!(kind("https://www.pornhub.com/channels/povd"), Some(Kind::User(..))));
        assert!(matches!(kind("https://www.pornhub.com/users/russianveet69"), Some(Kind::User(..))));
        assert_eq!(kind("https://www.pornhub.com/pornstar/jenny-blighe/videos/upload"), Some(Kind::Upload("pornhub.com".into(), "jenny-blighe".into())));
        assert_eq!(kind("https://www.pornhub.com/pornstar/jenny-blighe/videos?page=3"), Some(Kind::Paged("pornhub.com".into(), "pornstar/jenny-blighe/videos".into())));
        assert!(matches!(kind("https://www.pornhub.com/channels/povd/videos?o=ra"), Some(Kind::Paged(..))));
        assert!(matches!(kind("http://www.pornhub.com/users/zoe_ph/videos/public"), Some(Kind::Paged(..))));
        assert!(matches!(kind("https://www.pornhub.com/video/search?search=123"), Some(Kind::Paged(..))));
        assert!(matches!(kind("https://www.pornhub.com/categories/teen?page=3"), Some(Kind::Paged(..))));
        assert!(matches!(kind("https://www.pornhub.com/video/incategories/60fps-1/hd-porn"), Some(Kind::Paged(..))));
        assert!(matches!(kind("https://www.pornhub.com/hd"), Some(Kind::Paged(..))));
        assert_eq!(
            kind("https://de.pornhub.com/playlist/4667351?page=2"),
            Some(Kind::Playlist("pornhub.com".into(), "https://de.pornhub.com/playlist/4667351".into(), "4667351".into()))
        );
        assert!(kind("https://www.pornhub.com/").is_none());
        assert!(kind("https://www.example.com/view_video.php?viewkey=1").is_none());
    }

    #[test]
    fn js_variables() {
        let v = js_vars(r#"var ra = "https://ev.ph"/* x */;var rb="ncdn.com/a.mp4";var media_0=ra + rb;"#);
        assert_eq!(v["media_0"], "https://ev.phncdn.com/a.mp4");
        let page = "var itemsCount  = image[i];\n    itemsCount = 51 || 0;";
        assert_eq!(search(page, &[r"\bitemsCount\s*=\s*([0-9]+)\s*\|\|"]).as_deref(), Some("51"));
    }

    #[test]
    fn entries_and_pages() {
        let page = r#"<ul class="nav"><a href="/view_video.php?viewkey=zzz" title="menu">x</a></ul><div class="container">
            <a href="/view_video.php?viewkey=ph1&amp;pkey=9" class="x" title="One &amp; two">a</a>
            <a href="/view_video.php?viewkey=ph1" title="One">a</a>
            <a href="view_video.php?viewkey=ph2" data-x title="Two">b</a><li class="page_next">"#;
        let e = page_entries(page, "pornhub.com");
        assert_eq!(e.len(), 2);
        assert_eq!(e[0].url, "https://www.pornhub.com/view_video.php?viewkey=ph1");
        assert_eq!(e[0].title.as_deref(), Some("One & two"));
        assert!(has_more(page));
        assert_eq!(with_page("https://www.pornhub.com/video?o=mv&page=2", 3), "https://www.pornhub.com/video?o=mv&page=3");
    }
}
