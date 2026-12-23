//! Nubiles-Porn members' area (`members.nubiles-porn.com/video/watch/<id>[/<slug>-s<season>e<episode>]`): the watch
//! page's HTML5 `<video>` files and its description, date, channel, performers and categories. The members' area
//! needs an account: pass `--cookies` from a signed-in browser, otherwise LOGIN_REQUIRED.

use super::common::{find_all, html5_formats, search, search_html, strip_tags};
use crate::extract::util::{date_from_unix, html_unescape, path_parts, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Http, Media, Result};

/// (id, display id).
fn parse(url: &str) -> Option<(String, Option<String>)> {
    let u = url::Url::parse(url).ok()?;
    if u.scheme() != "https" || u.host_str()? != "members.nubiles-porn.com" {
        return None;
    }
    let p = path_parts(url);
    match p.as_slice() {
        [v, w, id, rest @ ..] if v == "video" && w == "watch" && !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()) => {
            Some((id.clone(), rest.first().cloned().filter(|s| !s.is_empty())))
        }
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    parse(url).is_some()
}

/// The HTML inside the first element whose class list holds `class` (up to the first closing div, span, a or heading).
fn by_class(html: &str, class: &str) -> Option<String> {
    search(html, &[&format!(r#"(?s)<\w+[^>]*\bclass="[^"]*\b{class}\b[^"]*"[^>]*>(.*?)</(?:div|span|a|h\d)>"#)])
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (id, display) = parse(url).ok_or_else(|| ExtractError::unsupported(url))?;
    if !http.has_cookies_for(url) {
        return Err(ExtractError::login("Nubiles-Porn: the members' area needs an account (pass --cookies from a signed-in browser)"));
    }
    let (page_url, html) = http.get_text(url, &[]).await?;
    if page_url.contains("/login") || html.contains("authentication/login") && !html.contains("watch-page-video-wrapper") {
        return Err(ExtractError::login("Nubiles-Porn: the session in --cookies is not signed in"));
    }
    let wrapper = search(&html, &[r#"(?s)(<div[^>]*\bclass="[^"]*\bwatch-page-video-wrapper\b.*?</video>)"#]).unwrap_or_else(|| html.clone());
    let (formats, poster) = html5_formats(&page_url, &wrapper);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Nubiles-Porn: no video files on this page (is the account's membership active?)"));
    }
    let site = search(&html, &[r#"(?s)(<[^>]*class="[^"]*\bsite-link\b.*?</a>)"#]).unwrap_or_default();
    let channel_id = search(&site, &[r"/video/website/(\d+)"]);
    let channel = search(&site, &[r">\s*(\w+)\.com"]).map(|n| regex::Regex::new(r"([^A-Z]+)([A-Z]+)").map(|r| r.replace_all(&n, "$1 $2").into_owned()).unwrap_or(n));
    let ts = by_class(&html, "date").map(|d| strip_tags(&d)).and_then(|d| parse_date(&d));
    let cast: Vec<String> = find_all(&html, r#"(?s)class="[^"]*\bcontent-pane-performer\b[^"]*"[^>]*>(.*?)</a>"#)
        .into_iter()
        .map(|c| html_unescape(&strip_tags(&c)))
        .filter(|c| !c.is_empty())
        .collect();
    let categories = search(&html, &[r#"(?s)class="[^"]*\bcategories\b[^"]*"[^>]*>(.*?)</div>"#])
        .map(|c| find_all(&c, r#"(?s)class="[^"]*\bbtn\b[^"]*"[^>]*>(.*?)</a>"#).into_iter().map(|t| html_unescape(&strip_tags(&t))).filter(|t| !t.is_empty()).collect::<Vec<_>>())
        .unwrap_or_default();
    let mut tags = categories;
    tags.extend(cast.iter().cloned());
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: search_html(&html, &[r"<h2>([^<]+)</h2>"]).unwrap_or_else(|| display.clone().unwrap_or(id)),
        extractor: "NubilesPorn".into(),
        webpage_url: page_url,
        thumbnail: poster,
        description: by_class(&html, "content-pane-description").map(|d| html_unescape(&strip_tags(&d))).filter(|d| !d.is_empty()),
        channel,
        channel_id,
        like_count: search(&html, &[r#"id="likecount"[^>]*>\s*(\d+)"#]).and_then(|v| v.parse().ok()),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        tags,
        age_limit: Some(18),
        formats,
        ..Default::default()
    }))
}

/// Unix time of `Feb 12, 2023` or an ISO date.
fn parse_date(s: &str) -> Option<i64> {
    let s = s.trim();
    if let Some(t) = unix_from_iso(s).filter(|_| s.chars().next().is_some_and(|c| c.is_ascii_digit())) {
        return Some(t);
    }
    let c = regex::Regex::new(r"([A-Za-z]{3})[a-z]*\.?\s+(\d{1,2}),?\s+(\d{4})").ok()?.captures(s)?;
    const M: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    let m = M.iter().position(|m| c[1].eq_ignore_ascii_case(m))? + 1;
    unix_from_iso(&format!("{}-{m:02}-{:02}", &c[3], c[2].parse::<u32>().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_fields() {
        assert_eq!(
            parse("https://members.nubiles-porn.com/video/watch/165320/trying-to-focus-my-one-track-mind-s3e1"),
            Some(("165320".into(), Some("trying-to-focus-my-one-track-mind-s3e1".into())))
        );
        assert_eq!(parse("https://members.nubiles-porn.com/video/watch/165320"), Some(("165320".into(), None)));
        assert!(!matches("https://nubiles-porn.com/video/watch/165320"));
        assert_eq!(parse_date("Feb 12, 2023"), Some(1676160000));
        let html = r#"<div class="content-pane-description"><p>Hi &amp; bye</p></div><span class="date">Feb 12, 2023</span>"#;
        assert_eq!(by_class(html, "content-pane-description").map(|d| html_unescape(&strip_tags(&d))).as_deref(), Some("Hi & bye"));
        assert_eq!(by_class(html, "date").as_deref(), Some("Feb 12, 2023"));
    }
}
