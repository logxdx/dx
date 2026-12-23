//! Newgrounds: movies and audio (`newgrounds.com/portal/view/<id>`, `newgrounds.com/audio/listen/<id>`), collections
//! and search results (`newgrounds.com/collection/<name>`, `newgrounds.com/<kind>/search/<field>/<terms>`) and a
//! user's movies or audio (`<user>.newgrounds.com/movies`, `/audio`). Adult-rated items need `--cookies` from a
//! signed-in account (Newgrounds answers 401); its "NG Guard" bot check is answered BLOCKED.

use super::common::get_status;
use crate::extract::util::{host, html_title, html_unescape, meta, path_parts, unix_from_iso, date_from_unix};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use regex::Regex;
use serde_json::Value;

#[derive(Debug, PartialEq)]
enum Kind {
    Item(String),
    List(String),
    User(String),
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn kind(url: &str) -> Option<Kind> {
    let h = host(url);
    let p = path_parts(url);
    let p: Vec<&str> = p.iter().map(String::as_str).collect();
    if h == "newgrounds.com" {
        let digits = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
        return match p.as_slice() {
            ["audio", "listen", id] | ["portal", "view", id] | ["portal", "view", id, "format", "flash"] if digits(id) => {
                Some(Kind::Item(id.to_string()))
            }
            ["collection", name, ..] => Some(Kind::List(name.to_string())),
            [_, "search", _, terms, ..] => Some(Kind::List(terms.to_string())),
            _ => None,
        };
    }
    let user = h.strip_suffix(".newgrounds.com")?;
    if user.is_empty() || user.contains('.') || user == "www" {
        return None;
    }
    match p.as_slice() {
        ["movies"] | ["audio"] => Some(Kind::User(user.to_string())),
        _ => None,
    }
}

fn refusal(status: u16, body: &str, url: &str) -> Option<ExtractError> {
    match status {
        200..=299 => None,
        401 => Some(ExtractError::login("Newgrounds: this item is age-restricted (pass --cookies from a signed-in account)")),
        403 if body.contains("NG Guard") || body.contains("_guard/") => Some(ExtractError::blocked("newgrounds.com")),
        403 => Some(ExtractError::new("HTTP_FORBIDDEN", format!("{url} answered 403"))),
        404 | 410 => Some(ExtractError::unavailable("Newgrounds: no such item (or it was removed)")),
        s => Some(ExtractError::new("HTTP_STATUS", format!("{url} answered {s}"))),
    }
}

fn cap(re: &str, text: &str) -> Option<String> {
    Regex::new(re).ok()?.captures(text)?.get(1).map(|m| m.as_str().to_string())
}

fn clean(s: &str) -> String {
    let tags = Regex::new(r"<[^>]+>").expect("tag pattern");
    let t = html_unescape(&tags.replace_all(&s.replace("<br>", "\n").replace("<br/>", "\n").replace("</p>", "\n"), ""));
    t.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join("\n")
}

fn video_formats(v: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    if let Some(m) = v["sources"].as_object() {
        for (id, list) in m {
            for s in list.as_array().into_iter().flatten() {
                let Some(src) = s["src"].as_str().filter(|u| u.starts_with("http")) else { continue };
                let mut f = Format::http(id, src, "mp4");
                f.height = id.trim_end_matches(|c: char| !c.is_ascii_digit()).parse().ok();
                out.push(f);
            }
        }
    }
    out
}

async fn item(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let (status, _, html) = get_status(http, url, &[]).await?;
    if let Some(e) = refusal(status, &html, url) {
        return Err(e);
    }
    let mut uploader = None;
    let mut formats = Vec::new();
    if let Some(s) = cap(r#"embedController\(\[\{"url"\s*:\s*("[^"]+"),"#, &html) {
        if let Ok(u) = serde_json::from_str::<String>(&s) {
            let ext = crate::extract::util::url_ext(&u).unwrap_or_else(|| "mp3".into());
            let mut f = Format::http("source", &u, &ext);
            f.preference = Some(1);
            formats.push(f);
        }
    } else {
        let api = format!("https://www.newgrounds.com/portal/video/{id}");
        let (st, _, body) = get_status(http, &api, &[("Accept", "application/json"), ("Referer", url), ("X-Requested-With", "XMLHttpRequest")]).await?;
        if let Some(e) = refusal(st, &body, &api) {
            return Err(e);
        }
        let v: Value = serde_json::from_str(&body).map_err(|e| ExtractError::parse(format!("Newgrounds video data: {e}")))?;
        uploader = v["author"].as_str().map(str::to_string);
        formats = video_formats(&v);
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Newgrounds gave no media for this item"));
    }
    if formats.len() == 1 {
        formats[0].filesize = cap(r#""filesize"\s*:\s*["']?(\d+)["']?,"#, &html).and_then(|s| s.parse().ok());
        let audio = cap(r#""description"\s*:\s*["']?([^"']+)["']?,"#, &html).as_deref() == Some("Audio File") || url.contains("/audio/listen/");
        if audio {
            let codec = if formats[0].ext == "mp3" { "mp3" } else { "aac" };
            formats[0] = formats[0].clone().audio_only(codec);
        }
    }
    let uploader = uploader
        .or_else(|| cap(r"(?s)<h4[^>]*>(.+?)</h4>.*?<em>\s*(?:Author|Artist)\s*</em>", &html).map(|s| clean(&s)))
        .or_else(|| cap(r"(?:Author|Writer)\s*<a[^>]+>([^<]+)", &html).map(|s| clean(&s)));
    let ts = cap(r#"itemprop="(?:uploadDate|datePublished)"\s+content="([^"]+)""#, &html).and_then(|t| unix_from_iso(&t));
    let description = cap(r#"(?s)<div[^>]+id=["']author_comments["'][^>]*>(.*?)</div>"#, &html)
        .map(|s| clean(&s))
        .filter(|s| !s.is_empty())
        .or_else(|| meta(&html, &["og:description"]));
    let age = match cap(r#"<h2\s+class=["']rated-([etma])["']"#, &html).as_deref() {
        Some("t") => Some(13),
        Some("m") => Some(17),
        Some("a") => Some(18),
        _ => Some(0),
    };
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title: html_title(&html).unwrap_or_else(|| id.to_string()),
        extractor: "Newgrounds".into(),
        webpage_url: url.to_string(),
        uploader,
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: cap(r#""duration"\s*:\s*["']?(\d+)["']?"#, &html).and_then(|d| d.parse().ok()),
        thumbnail: meta(&html, &["og:image"]),
        description,
        age_limit: age,
        view_count: cap(r"(?s)<dt>\s*(?:Views|Listens)\s*</dt>\s*<dd>([\d.,]+)</dd>", &html).and_then(|v| v.replace([',', '.'], "").parse().ok()),
        formats,
        ..Default::default()
    }))
}

/// Links to movies and audio in `html` as (path, id), in page order, once each.
fn item_links(html: &str, class_filter: bool) -> Vec<(String, String)> {
    let re = Regex::new(r#"(<a[^>]+\bhref=["'][^"']+((?:portal/view|audio/listen)/(\d+))[^>]*>)"#).expect("link pattern");
    let class = Regex::new(r#"\bclass=["']([^"']*)["']"#).expect("class pattern");
    let mut out: Vec<(String, String)> = Vec::new();
    for c in re.captures_iter(html) {
        if class_filter {
            let cl = class.captures(&c[1]).map(|m| m[1].to_string()).unwrap_or_default();
            if !cl.split_whitespace().any(|x| x == "item-portalsubmission" || x == "item-audiosubmission") {
                continue;
            }
        }
        if !out.iter().any(|(_, id)| id == &c[3]) {
            out.push((c[2].to_string(), c[3].to_string()));
        }
    }
    out
}

fn entries(links: Vec<(String, String)>) -> Vec<Entry> {
    links
        .into_iter()
        .map(|(path, id)| Entry { url: format!("https://www.newgrounds.com/{path}"), id: Some(id), ..Default::default() })
        .collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Item(id) => item(http, url, &id).await,
        Kind::List(name) => {
            let (status, _, html) = get_status(http, url, &[]).await?;
            if let Some(e) = refusal(status, &html, url) {
                return Err(e);
            }
            let title = html_title(&html);
            // The left menu links to other items; the list is in the wide column.
            let body = html.find("class=\"column wide").map(|i| &html[i..]).unwrap_or(&html);
            Ok(Extracted::Playlist(Playlist {
                id: name.clone(),
                title: title.unwrap_or(name),
                extractor: "Newgrounds:playlist".into(),
                webpage_url: url.to_string(),
                uploader: None,
                entries: entries(item_links(body, true)),
            }))
        }
        Kind::User(user) => {
            let base = url.split(['?', '#']).next().unwrap_or(url).trim_end_matches('/').to_string();
            let mut links = Vec::new();
            for page in 1..=200 {
                let u = format!("{base}?page={page}");
                let (status, _, body) = get_status(http, &u, &[("Accept", "application/json, text/javascript, */*; q=0.01"), ("X-Requested-With", "XMLHttpRequest")]).await?;
                if let Some(e) = refusal(status, &body, &u) {
                    return Err(e);
                }
                let v: Value = serde_json::from_str(&body).map_err(|e| ExtractError::parse(format!("Newgrounds user page: {e}")))?;
                let mut found = 0;
                // `items` is {year: [html, ...]} (or a list of such lists).
                let groups: Vec<&Value> = match &v["items"] {
                    Value::Object(m) => m.values().collect(),
                    Value::Array(a) => a.iter().collect(),
                    _ => Vec::new(),
                };
                for g in groups {
                    for post in g.as_array().into_iter().flatten().filter_map(Value::as_str) {
                        for l in item_links(post, false) {
                            if !links.iter().any(|(_, id)| id == &l.1) {
                                links.push(l);
                                found += 1;
                            }
                        }
                    }
                }
                if found == 0 {
                    break;
                }
            }
            Ok(Extracted::Playlist(Playlist {
                id: user.clone(),
                title: user.clone(),
                extractor: "Newgrounds:user".into(),
                webpage_url: base,
                uploader: Some(user),
                entries: entries(links),
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(kind("https://www.newgrounds.com/audio/listen/549479"), Some(Kind::Item("549479".into())));
        assert_eq!(kind("https://www.newgrounds.com/portal/view/1"), Some(Kind::Item("1".into())));
        assert_eq!(kind("https://www.newgrounds.com/portal/view/297383/format/flash"), Some(Kind::Item("297383".into())));
        assert_eq!(kind("https://www.newgrounds.com/collection/cats"), Some(Kind::List("cats".into())));
        assert_eq!(kind("http://www.newgrounds.com/audio/search/title/cats"), Some(Kind::List("cats".into())));
        assert_eq!(kind("https://burn7.newgrounds.com/audio"), Some(Kind::User("burn7".into())));
        assert_eq!(kind("https://brian-beaton.newgrounds.com/movies/"), Some(Kind::User("brian-beaton".into())));
        assert_eq!(kind("https://burn7.newgrounds.com/art"), None);
        assert_eq!(kind("https://www.newgrounds.com/games"), None);
    }

    #[test]
    fn parsing() {
        let html = r#"<a href="https://www.newgrounds.com/portal/view/1" class="item-portalsubmission">x</a>
            <a href="https://www.newgrounds.com/audio/listen/2" class="other">y</a>
            <a class="item-audiosubmission" href="//www.newgrounds.com/audio/listen/3">z</a>"#;
        let l = item_links(html, true);
        assert_eq!(l, vec![("portal/view/1".to_string(), "1".to_string()), ("audio/listen/3".to_string(), "3".to_string())]);
        assert_eq!(item_links(html, false).len(), 3);
        let v = serde_json::json!({"sources": {"360p": [{"src": "https://a/360.mp4"}], "720p": [{"src": "https://a/720.mp4"}]}});
        let f = video_formats(&v);
        assert_eq!(f.len(), 2);
        assert!(f.iter().any(|f| f.height == Some(720)));
        assert_eq!(refusal(401, "", "u").unwrap().code, "LOGIN_REQUIRED");
        assert_eq!(refusal(403, "<title>NG Guard</title>", "u").unwrap().code, "BLOCKED");
        assert!(refusal(200, "", "u").is_none());
    }
}
