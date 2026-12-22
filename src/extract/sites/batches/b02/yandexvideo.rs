//! Yandex video: the Efir player (`yandex.ru/portal/video?stream_id=<id>`, `yandex.ru/efir?stream_id=`,
//! `frontend.vh.yandex.ru/player/<id>`) through the player's GraphQL and JSON APIs, and Yandex video search previews
//! (`yandex.<tld>/video/preview/<filmId>`), which point to the site that hosts the video (VK, OK, YouTube, ...).

use crate::extract::util::{host, jnum, jstr, path_parts, query_param, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

#[derive(Debug, PartialEq)]
enum Target {
    Stream(String),
    Preview(String),
}

fn stream_id_ok(id: &str) -> bool {
    (id.len() == 32 && id.chars().all(|c| c.is_ascii_hexdigit()))
        || (id.len() == 12 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'))
}

/// `yandex.ru`, `yandex.com`, `yandex.com.tr`, `yandex.co.il`, ...
fn is_yandex(h: &str) -> bool {
    let Some(rest) = h.strip_prefix("yandex.") else { return false };
    let parts: Vec<&str> = rest.split('.').collect();
    match parts.as_slice() {
        [tld] => (2..=3).contains(&tld.len()) && tld.chars().all(|c| c.is_ascii_alphabetic()),
        [a, b] => (2..=3).contains(&a.len()) && matches!(*b, "am" | "ge" | "il" | "tr"),
        _ => false,
    }
}

fn target(url: &str) -> Option<Target> {
    if !url.starts_with("http") {
        return None;
    }
    let h = host(url);
    let p = path_parts(url);
    let p: Vec<&str> = p.iter().map(String::as_str).collect();
    if h == "frontend.vh.yandex.ru" {
        return match p.as_slice() {
            ["player", id] if stream_id_ok(id) => Some(Target::Stream(id.to_string())),
            _ => None,
        };
    }
    if !is_yandex(&h) {
        return None;
    }
    if h == "yandex.ru" && matches!(p.as_slice(), [] | ["portal", "video" | "efir"] | ["efir"]) {
        return query_param(url, "stream_id").filter(|id| stream_id_ok(id)).map(Target::Stream);
    }
    match p.as_slice() {
        ["video", "preview"] => query_param(url, "filmId").filter(|id| id.chars().all(|c| c.is_ascii_digit()) && !id.is_empty()).map(Target::Preview),
        ["video", "preview", id] if !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()) => Some(Target::Preview(id.to_string())),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    target(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match target(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Target::Stream(id) => stream(http, &id).await,
        Target::Preview(id) => preview(http, url, &id).await,
    }
}

const GRAPHQL_FIELDS: &str =
    "computed_title content_url description dislikes duration likes program_title release_date release_date_ut release_year restriction_age season start_time streams thumbnail title views_count";

async fn stream(http: &Http, id: &str) -> Result<Extracted> {
    let q = format!("{{\n  player(content_id: \"{id}\") {{\n    {GRAPHQL_FIELDS}\n  }}\n}}");
    let from_graphql = http
        .post_raw("https://frontend.vh.yandex.ru/graphql", q, &[("Content-Type", "application/json")])
        .await
        .ok()
        .map(|v| v["player"]["content"].clone())
        .filter(|c| c.is_object() && c.get("error").is_none());
    let content = match from_graphql {
        Some(c) => c,
        None => {
            let v = http
                .get_json(&format!("https://frontend.vh.yandex.ru/v23/player/{id}.json?stream_options=hires&disable_trackings=1"), &[])
                .await
                .map_err(|e| if e.code == "NOT_FOUND" { ExtractError::unavailable("Yandex: this video does not exist") } else { e })?;
            v["content"].clone()
        }
    };
    if !content.is_object() || content.get("error").is_some() {
        return Err(ExtractError::unavailable(format!(
            "Yandex: {}",
            jstr(&content, &["error"]).unwrap_or_else(|| "this video does not exist".into())
        )));
    }
    let (formats, drm) = formats_from(&content);
    if formats.is_empty() {
        return Err(if drm { ExtractError::drm("Yandex") } else { ExtractError::unavailable("Yandex gave no streams for this video") });
    }
    let ts = ["release_date", "release_date_ut", "start_time"].iter().find_map(|k| jnum(&content, &[k])).map(|t| t as i64);
    let title = jstr(&content, &["title"]).or_else(|| jstr(&content, &["computed_title"])).unwrap_or_else(|| id.to_string());
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title,
        extractor: "YandexVideo".into(),
        webpage_url: format!("https://yandex.ru/portal/video?stream_id={id}"),
        description: jstr(&content, &["description"]),
        thumbnail: jstr(&content, &["thumbnail"]).map(|t| crate::extract::util::abs_url(&t)),
        duration: jnum(&content, &["duration"]),
        timestamp: ts,
        upload_date: ts.map(crate::extract::util::date_from_unix),
        view_count: jnum(&content, &["views_count"]).map(|x| x as u64),
        like_count: jnum(&content, &["likes"]).map(|x| x as u64),
        age_limit: jnum(&content, &["restriction_age"]).map(|x| x as u32),
        formats,
        ..Default::default()
    }))
}

/// The streams, and whether any was skipped as DRM-protected.
fn formats_from(content: &Value) -> (Vec<Format>, bool) {
    let mut urls: Vec<(String, bool)> = content["streams"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| Some((jstr(s, &["url"])?, s.get("drmConfig").is_some_and(|d| !d.is_null()) || s.get("drm_type").is_some_and(|d| !d.is_null()))))
        .collect();
    urls.extend(jstr(content, &["content_url"]).map(|u| (u, false)));
    let mut seen = std::collections::HashSet::new();
    let (mut out, mut drm) = (Vec::new(), false);
    for (u, is_drm) in urls {
        if !u.starts_with("http") || !seen.insert(u.clone()) {
            continue;
        }
        if is_drm {
            drm = true;
            continue;
        }
        match url_ext(&u).as_deref() {
            Some("ismc") => {}
            Some("m3u8") => out.push(Format::hls(&format!("hls-{}", out.len()), &u)),
            Some("mpd") => out.push(Format::dash(&format!("dash-{}", out.len()), &u)),
            ext => out.push(Format::http(&format!("http-{}", out.len()), &u, ext.unwrap_or("mp4"))),
        }
    }
    (out, drm)
}

/// The hosting site's link from a search preview page.
fn preview_link(html: &str, film_id: &str) -> Option<String> {
    // The clip's object: `"player":{..."videoUrl":"<link>"...},"parentClipId":"<film id>"`.
    static VU: OnceLock<Regex> = OnceLock::new();
    let re = VU.get_or_init(|| Regex::new(r#""videoUrl":("(?:[^"\\]|\\.)*")"#).unwrap());
    let decode = |s: &str| serde_json::from_str::<String>(s).ok().filter(|u| u.starts_with("http") || u.starts_with("//"));
    let anchor = html.find(&format!(r#""parentClipId":"{film_id}""#));
    let near = anchor.and_then(|a| {
        let from = a.saturating_sub(4000);
        let from = (0..=from).rev().find(|i| html.is_char_boundary(*i)).unwrap_or(0);
        re.captures_iter(&html[from..a]).last().and_then(|c| decode(&c[1]))
    });
    let found = near.or_else(|| re.captures(html).and_then(|c| decode(&c[1]))).or_else(|| {
        // The older page: `window.Ya.__inline_params__ = JSON.parse('..."video":{..."url":...}')`.
        static OLD: OnceLock<Regex> = OnceLock::new();
        let re = OLD.get_or_init(|| Regex::new(r#"window\.Ya\.__inline_params__\s*=\s*JSON\.parse\('([^']+)'\)"#).unwrap());
        let raw = re.captures(html)?[1].to_string();
        // A JS string holding JSON: unescape it as a JSON string, then read it (or read it as is).
        let v: Value = serde_json::from_str::<String>(&format!("\"{raw}\""))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .or_else(|| serde_json::from_str(&raw).ok())?;
        jstr(&v, &["video", "url"])
    })?;
    Some(crate::extract::util::abs_url(&found))
}

async fn preview(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let (final_url, html) = http.get_text(url, &[]).await?;
    if final_url.contains("/showcaptcha") {
        return Err(ExtractError::blocked("yandex.ru"));
    }
    let link = preview_link(&html, id).ok_or_else(|| ExtractError::unavailable("Yandex: this preview names no video"))?;
    Ok(Extracted::Url { url: link })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        let s = |x: &str| Some(Target::Stream(x.into()));
        let p = |x: &str| Some(Target::Preview(x.into()));
        assert_eq!(target("https://yandex.ru/portal/video?stream_id=4dbb36ec4e0526d58f9f2dc8f0ecf374"), s("4dbb36ec4e0526d58f9f2dc8f0ecf374"));
        assert_eq!(target("https://yandex.ru/portal/efir?stream_id=4dbb262b4fe5cf15a215de4f34eee34d&from=morda"), s("4dbb262b4fe5cf15a215de4f34eee34d"));
        assert_eq!(target("https://yandex.ru/?stream_id=4dbb262b4fe5cf15a215de4f34eee34d"), s("4dbb262b4fe5cf15a215de4f34eee34d"));
        assert_eq!(target("https://frontend.vh.yandex.ru/player/4dbb262b4fe5cf15a215de4f34eee34d?from=morda"), s("4dbb262b4fe5cf15a215de4f34eee34d"));
        assert_eq!(target("https://yandex.ru/?stream_channel=1538487871&stream_id=4132a07f71fb0396be93d74b3477131d"), s("4132a07f71fb0396be93d74b3477131d"));
        assert_eq!(target("https://yandex.ru/efir?stream_active=watching&stream_id=v7a2dZ-v5mSI&from_block=efir_newtab"), s("v7a2dZ-v5mSI"));
        assert_eq!(target("https://yandex.ru/video/preview/?filmId=10682852472978372885&text=summer"), p("10682852472978372885"));
        assert_eq!(target("https://yandex.ru/video/preview/5275069442094787341"), p("5275069442094787341"));
        assert_eq!(target("https://yandex.com/video/preview/?text=dossier&filmId=5794987234584444632"), p("5794987234584444632"));
        assert_eq!(target("https://yandex.com.tr/video/preview/123"), p("123"));
        assert_eq!(target("https://yandex.ru/video/search?text=x"), None);
        assert_eq!(target("https://yandex.ru/?stream_id=short"), None);
        assert_eq!(target("https://notyandex.ru/video/preview/123"), None);
    }

    #[test]
    fn previews_and_streams() {
        let html = r#"{"a":{"player":{"embedUrl":"https://vkvideo.ru/x","playerId":"vk","videoUrl":"http:\/\/vk.com\/video-8320355_144316360"},"parentClipId":"112"}}"#;
        assert_eq!(preview_link(html, "112").as_deref(), Some("http://vk.com/video-8320355_144316360"));
        // The page escapes the JSON's quotes as `"`.
        let old = format!("window.Ya.__inline_params__ = JSON.parse('{}');", r#"{"video":{"url":"https://ok.ru/video/1352565459459"}}"#.replace('"', "\\u0022"));
        assert!(old.contains("\\u0022video"));
        assert_eq!(preview_link(&old, "1").as_deref(), Some("https://ok.ru/video/1352565459459"));
        let c = serde_json::json!({"streams": [{"url": "https://s/a.m3u8"}, {"url": "https://s/b.mpd", "drmConfig": {"x": 1}}, {"url": "https://s/c.ismc"}], "content_url": "https://s/a.m3u8"});
        let (f, drm) = formats_from(&c);
        assert_eq!(f.len(), 1);
        assert!(drm);
    }
}
