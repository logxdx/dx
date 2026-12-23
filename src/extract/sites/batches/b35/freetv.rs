//! FreeTV (`freetv.com/peliculas/<slug>`, `freetv.com/series/<slug>`): Spanish-language films and series through the
//! site's WordPress AJAX API (`olyott_video_play` for a film, `olyott_get_dynamic_series_content` for a season's
//! episodes, each with its HLS stream).

use super::common::{post_form_status, re, search};
use crate::extract::util::{html_unescape, jstr};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;
use std::sync::OnceLock;

const AJAX: &str = "https://www.freetv.com/wordpress/wp-admin/admin-ajax.php";

#[derive(Debug, PartialEq)]
enum Kind {
    Movie(String),
    Series(String),
}

fn kind(url: &str) -> Option<Kind> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"^https?://(?:www\.)?freetv\.com/(peliculas|series)/([^/?#]+)").captures(url)?;
    Some(if &c[1] == "peliculas" { Kind::Movie(c[2].to_string()) } else { Kind::Series(c[2].to_string()) })
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

async fn api(http: &Http, form: &[(&str, &str)]) -> Result<Value> {
    let (status, body) = post_form_status(http, AJAX, form, &[]).await?;
    if status == 404 {
        return Err(ExtractError::unavailable("FreeTV: the site's video API is gone (the site was redesigned)"));
    }
    let v: Value = serde_json::from_str(&body).map_err(|_| ExtractError::parse(format!("FreeTV: the API answered {status} without JSON")))?;
    Ok(v["data"].clone())
}

async fn page(http: &Http, url: &str) -> Result<String> {
    http.get_text(url, &[]).await.map(|(_, p)| p).map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("FreeTV: no such page (the site was redesigned)"),
        _ => e,
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (base, item) = super::common::split_item(url);
    match kind(&base).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Movie(_) => {
            let html = page(http, url).await?;
            let id = search(&html, &[r#"class=["'][^>]+postid-(\d+)"#, r"<link[^>]+freetv.com/\?p=(\d+)", r#"<div[^>]+data-params=["'][^>]+post_id=(\d+)"#])
                .ok_or_else(|| ExtractError::unavailable("FreeTV: no video on this page"))?;
            let d = api(http, &[("action", "olyott_video_play"), ("contentID", &id)]).await?;
            let m = &d["displayMeta"];
            let stream = jstr(m, &["streamURLVideo"]).ok_or_else(|| ExtractError::unavailable("FreeTV: no stream for this film"))?;
            Ok(Extracted::Video(Media {
                id: jstr(m, &["contentID"]).unwrap_or(id),
                title: jstr(m, &["title"]).unwrap_or_default(),
                extractor: "FreeTvMovies".into(),
                webpage_url: url.into(),
                description: jstr(m, &["desc"]),
                formats: vec![Format::hls("hls", &stream)],
                ..Default::default()
            }))
        }
        Kind::Series(slug) => {
            let html = page(http, &base).await?;
            let title = search(&html, &[r#"<h1[^>]+class=["']synopis[^>]>([^<]+)"#]).map(|t| html_unescape(t.trim()));
            static OPT: OnceLock<regex::Regex> = OnceLock::new();
            let seasons: Vec<String> = re(&OPT, r#"<option[^>]+value=["'](\d+)["']"#).captures_iter(&html).map(|c| c[1].to_string()).collect();
            let mut entries = Vec::new();
            for s in &seasons {
                let d = api(http, &[("contentID", s), ("action", "olyott_get_dynamic_series_content"), ("type", "list"), ("perPage", "1000")]).await?;
                for e in d["1"].as_array().into_iter().flatten() {
                    let Some(eid) = jstr(e, &["contentID"]) else { continue };
                    if item.as_deref() == Some(eid.as_str()) {
                        let stream = jstr(e, &["streamURL"]).ok_or_else(|| ExtractError::unavailable("FreeTV: no stream for this episode"))?;
                        return Ok(Extracted::Video(Media {
                            title: jstr(e, &["fullTitle"]).unwrap_or(eid.clone()),
                            id: eid,
                            extractor: "FreeTv".into(),
                            webpage_url: base.clone(),
                            description: jstr(e, &["description"]),
                            channel: title.clone(),
                            formats: vec![Format::hls("hls", &stream)],
                            ..Default::default()
                        }));
                    }
                    entries.push(Entry { url: super::common::item_link(&base, &eid), title: jstr(e, &["fullTitle"]), id: Some(eid), ..Default::default() });
                }
            }
            if item.is_some() {
                return Err(ExtractError::unavailable("FreeTV: no such episode"));
            }
            Ok(Extracted::Playlist(Playlist { id: slug.clone(), title: title.unwrap_or(slug), extractor: "FreeTv".into(), webpage_url: base, uploader: None, entries }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(kind("https://www.freetv.com/peliculas/atrapame-si-puedes/"), Some(Kind::Movie("atrapame-si-puedes".into())));
        assert_eq!(kind("https://www.freetv.com/series/el-detective-l/"), Some(Kind::Series("el-detective-l".into())));
        assert!(!matches("https://www.freetv.com/"));
    }
}
