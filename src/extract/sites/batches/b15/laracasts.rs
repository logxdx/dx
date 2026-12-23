//! Laracasts episodes (`laracasts.com/series/<series>/episodes/<n>`) and series (`laracasts.com/series/<series>`), read
//! from the Inertia page data. Episodes play from Laracasts' own HLS (`media.laracasts.com`, which wants the
//! `lc_video_auth` cookie the page sets) or, on older pages, an embedded Vimeo video. Subscriber-only episodes need
//! `--cookies` from a subscribed account.

use crate::extract::util::{html_unescape, jnum, jstr, path_parts, smuggle_referer};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle};
use regex::Regex;
use serde_json::Value;

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

#[derive(Debug, PartialEq)]
enum Kind {
    Episode(String, String),
    Series(String),
}

fn kind(url: &str) -> Option<Kind> {
    if crate::extract::util::host(url) != "laracasts.com" {
        return None;
    }
    let p = path_parts(url);
    let slug_ok = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    match p.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["series", slug, "episodes", n] if slug_ok(slug) && n.chars().all(|c| c.is_ascii_digit()) => {
            Some(Kind::Episode(slug.to_string(), n.to_string()))
        }
        ["series", slug] if slug_ok(slug) => Some(Kind::Series(slug.to_string())),
        _ => None,
    }
}

/// The Inertia page object: `<script data-page="app" type="application/json">` (Inertia 2) or the `data-page`
/// attribute of `<div id="app">` (older pages).
fn page_props(html: &str) -> Option<Value> {
    let script = Regex::new(r#"(?s)<script[^>]*\bdata-page=["']app["'][^>]*>(.*?)</script>"#).ok()?;
    if let Some(c) = script.captures(html) {
        if let Ok(v) = serde_json::from_str::<Value>(c[1].trim()) {
            return Some(v["props"].clone());
        }
    }
    let attr = Regex::new(r#"(?s)<div[^>]*\bid=["']app["'][^>]*\bdata-page=["']([^"']*)["']"#).ok()?;
    let raw = attr.captures(html)?.get(1)?.as_str();
    serde_json::from_str::<Value>(&html_unescape(raw)).ok().map(|v| v["props"].clone())
}

/// `YYYYMMDD` from `March 12, 2024`.
fn date_from_words(s: &str) -> Option<String> {
    const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    let mut it = s.split(|c: char| c == ' ' || c == ',').filter(|x| !x.is_empty());
    let m = it.next()?.to_ascii_lowercase();
    let month = MONTHS.iter().position(|x| m.starts_with(x))? + 1;
    let day: u32 = it.next()?.trim_end_matches(|c: char| c.is_ascii_alphabetic()).parse().ok()?;
    let year: u32 = it.next()?.parse().ok()?;
    Some(format!("{year:04}{month:02}{day:02}"))
}

fn strip_html(s: &str) -> String {
    let tags = Regex::new(r"<[^>]+>").expect("tag pattern");
    html_unescape(tags.replace_all(s, "").trim())
}

fn episode_media(ep: &Value, series_slug: &str, cookie: Option<&str>) -> Result<Extracted> {
    let id = ep["id"].as_u64().map(|n| n.to_string()).unwrap_or_default();
    let title = jstr(ep, &["title"]).map(|t| strip_html(&t)).unwrap_or_else(|| id.clone());
    let position = ep["position"].as_u64();
    let webpage_url = match position {
        Some(n) => format!("https://laracasts.com/series/{series_slug}/episodes/{n}"),
        None => format!("https://laracasts.com{}", jstr(ep, &["path"]).unwrap_or_default()),
    };
    let src = jstr(ep, &["cloudflarePlayback", "src"]);
    if src.is_none() {
        if let Some(vimeo) = ep["vimeoId"].as_u64().map(|n| n.to_string()).or_else(|| jstr(ep, &["vimeoId"])) {
            return Ok(Extracted::Url {
                url: smuggle_referer(&format!("https://player.vimeo.com/video/{vimeo}"), "https://laracasts.com/"),
            });
        }
        return Err(ExtractError::login("Laracasts: this episode is for subscribers (pass --cookies from a subscribed account)"));
    }
    let src = src.unwrap_or_default();
    let mut f = Format::hls("hls", &src);
    if let Some(c) = cookie {
        f = f.header("Cookie", c);
    }
    let mut media = Media {
        id,
        title,
        extractor: "laracasts".into(),
        webpage_url,
        description: jstr(ep, &["body"]).map(|b| strip_html(&b)).filter(|b| !b.is_empty()),
        duration: jnum(ep, &["length"]),
        upload_date: jstr(ep, &["dateSegments", "published"]).and_then(|d| date_from_words(&d)),
        thumbnail: jstr(ep, &["largeThumbnail"]).or_else(|| jstr(ep, &["cloudflarePlayback", "poster"])),
        uploader: jstr(ep, &["author", "profile", "full_name"]).or_else(|| jstr(ep, &["author", "username"])),
        uploader_id: jstr(ep, &["author", "username"]),
        formats: vec![f],
        ..Default::default()
    };
    // The captions sit behind the same cookie (dx fetches subtitles with the media's headers).
    if let Some(c) = cookie {
        media.http_headers.insert("Cookie".into(), c.to_string());
    }
    for cap in ep["cloudflarePlayback"]["captions"].as_array().into_iter().flatten() {
        let (Some(url), Some(lang)) = (jstr(cap, &["src"]), jstr(cap, &["language"])) else { continue };
        let auto = jstr(cap, &["source"]).as_deref() == Some("ai_translation");
        let sub = Subtitle { url, ext: "vtt".into(), name: jstr(cap, &["label"]) };
        if auto {
            media.automatic_captions.entry(lang).or_default().push(sub);
        } else {
            media.subtitles.entry(lang).or_default().push(sub);
        }
    }
    Ok(Extracted::Video(media))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let k = kind(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let page = match &k {
        Kind::Episode(s, n) => format!("https://laracasts.com/series/{s}/episodes/{n}"),
        Kind::Series(s) => format!("https://laracasts.com/series/{s}"),
    };
    let (_, html, set) = http.get_with_cookies(&page, &[]).await?;
    let props = page_props(&html).ok_or_else(|| ExtractError::parse("Laracasts: no page data"))?;
    match k {
        Kind::Episode(slug, _) => {
            let lesson = &props["lesson"];
            if !lesson.is_object() {
                return Err(ExtractError::unavailable("Laracasts: no such episode"));
            }
            // The HLS host checks the short-lived `lc_video_auth` cookie the page just set (or the one passed with
            // --cookies, which Http already sends).
            let auth: Vec<String> = set.into_iter().filter(|c| c.starts_with("lc_video_auth=")).collect();
            let cookie = (!auth.is_empty()).then(|| auth.join("; "));
            episode_media(lesson, &slug, cookie.as_deref())
        }
        Kind::Series(slug) => {
            let series = &props["series"];
            let mut entries = Vec::new();
            for ch in series["chapters"].as_array().into_iter().flatten() {
                for ep in ch["episodes"].as_array().into_iter().flatten() {
                    let Some(n) = ep["position"].as_u64() else { continue };
                    entries.push(Entry {
                        url: format!("https://laracasts.com/series/{slug}/episodes/{n}"),
                        id: ep["id"].as_u64().map(|i| i.to_string()),
                        title: jstr(ep, &["title"]).map(|t| strip_html(&t)),
                        duration: jnum(ep, &["length"]),
                        uploader: None,
                    });
                }
            }
            Ok(Extracted::Playlist(Playlist {
                id: series["id"].as_u64().map(|i| i.to_string()).unwrap_or_else(|| slug.clone()),
                title: jstr(series, &["title"]).unwrap_or_else(|| slug.clone()),
                extractor: "laracasts:series".into(),
                webpage_url: page,
                uploader: jstr(series, &["author", "profile", "full_name"]),
                entries,
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(
            kind("https://laracasts.com/series/30-days-to-learn-laravel-11/episodes/1"),
            Some(Kind::Episode("30-days-to-learn-laravel-11".into(), "1".into()))
        );
        assert_eq!(kind("https://laracasts.com/series/30-days-to-learn-laravel-11"), Some(Kind::Series("30-days-to-learn-laravel-11".into())));
        assert_eq!(kind("https://laracasts.com/series/x/episodes/1/comments"), None);
        assert_eq!(kind("https://laracasts.com/discuss"), None);
        assert_eq!(kind("https://example.com/series/x"), None);
    }

    #[test]
    fn page_data() {
        let html = r#"<script data-page="app" type="application/json">{"props":{"lesson":{"id":3}}}</script>"#;
        assert_eq!(page_props(html).unwrap()["lesson"]["id"], 3);
        let old = r#"<div id="app" data-page="{&quot;props&quot;:{&quot;series&quot;:{&quot;id&quot;:210}}}"></div>"#;
        assert_eq!(page_props(old).unwrap()["series"]["id"], 210);
        assert_eq!(date_from_words("March 12, 2024").as_deref(), Some("20240312"));
        assert_eq!(date_from_words("Mar 2nd, 2024").as_deref(), Some("20240302"));
    }

    #[test]
    fn episode() {
        let ep: Value = serde_json::json!({"id": 3118, "title": "Hello, Laravel", "position": 1, "length": 519,
            "cloudflarePlayback": {"src": "https://media.laracasts.com/v/hls/master.m3u8",
              "captions": [{"src": "https://x/en.vtt", "language": "en", "source": "mux"}]}});
        let Extracted::Video(m) = episode_media(&ep, "s", Some("lc_video_auth=1")).unwrap() else { panic!() };
        assert_eq!(m.webpage_url, "https://laracasts.com/series/s/episodes/1");
        assert_eq!(m.formats[0].http_headers.get("Cookie").map(String::as_str), Some("lc_video_auth=1"));
        assert!(m.subtitles.contains_key("en"));
        let locked: Value = serde_json::json!({"id": 1, "title": "x"});
        assert_eq!(episode_media(&locked, "s", None).unwrap_err().code, "LOGIN_REQUIRED");
    }
}
