//! Iltalehti articles (`iltalehti.fi/<section>/a/<id>`): the JW Player videos of the article (its main media and the
//! ones in its body), from the page's `window.App` state. One video is returned as a video, several as a playlist of
//! JW links.

use super::common::{js_json_after, jw_media, jw_url, page};
use crate::extract::util::{jstr, path_parts};
use crate::extract::{Entry, ExtractError, Extracted, Http, Playlist, Result};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

pub fn matches(url: &str) -> bool {
    article_id(url).is_some()
}

fn article_id(url: &str) -> Option<String> {
    if crate::extract::util::host(url) != "iltalehti.fi" {
        return None;
    }
    let p = path_parts(url);
    (p.len() >= 3 && p[1] == "a").then(|| p[2].clone())
}

/// (JW media ids, article title) from the `window.App` state.
fn videos(app: &Value) -> (Vec<String>, Option<String>) {
    let mut ids: Vec<String> = Vec::new();
    let mut title = None;
    let arts: Vec<&Value> = match &app["state"]["articles"] {
        Value::Object(o) => o.values().collect(),
        Value::Array(a) => a.iter().collect(),
        _ => vec![],
    };
    for a in arts {
        let items = &a["items"];
        if title.is_none() {
            title = jstr(items, &["canonical_title"]);
        }
        let mut props: Vec<&Value> = vec![&items["main_media"]["properties"]];
        props.extend(items["body"].as_array().into_iter().flatten().map(|b| &b["properties"]));
        for p in props {
            if jstr(p, &["provider"]).as_deref() == Some("jwplayer") {
                if let Some(id) = jstr(p, &["id"]).filter(|i| !ids.contains(i)) {
                    ids.push(id);
                }
            }
        }
    }
    (ids, title)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = article_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page_url, html) = page(http, url, "Iltalehti", &[]).await?;
    static RE: OnceLock<Regex> = OnceLock::new();
    let app = js_json_after(&html, RE.get_or_init(|| Regex::new(r"<script>\s*window\.App\s*=").unwrap()))
        .ok_or_else(|| ExtractError::parse("Iltalehti: no article data in the page"))?;
    let (ids, title) = videos(&app);
    match ids.as_slice() {
        [] => Err(ExtractError::unavailable("Iltalehti: no video in this article")),
        [one] => Ok(Extracted::Video(jw_media(http, one, "iltalehti", &page_url).await?)),
        _ => Ok(Extracted::Playlist(Playlist {
            id,
            title: title.unwrap_or_default(),
            extractor: "iltalehti".into(),
            webpage_url: page_url,
            entries: ids.iter().map(|i| Entry { url: jw_url(i), id: Some(i.clone()), ..Default::default() }).collect(),
            ..Default::default()
        })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_state() {
        assert_eq!(article_id("https://www.iltalehti.fi/ulkomaat/a/9fbd067f-94e4-46cd-8748-9d958eb4dae2").as_deref(), Some("9fbd067f-94e4-46cd-8748-9d958eb4dae2"));
        assert!(article_id("https://www.iltalehti.fi/ulkomaat").is_none());
        let app: Value = serde_json::from_str(
            r#"{"state":{"articles":{"x":{"items":{"canonical_title":"T","main_media":{"properties":{"provider":"jwplayer","id":"gYjjaf1L"}},
            "body":[{"properties":{"provider":"youtube","id":"zzz"}},{"properties":{"provider":"jwplayer","id":"18R6zkLi"}},{"type":"p"}]}}}}}"#,
        )
        .unwrap();
        assert_eq!(videos(&app), (vec!["gYjjaf1L".to_string(), "18R6zkLi".to_string()], Some("T".into())));
    }
}
