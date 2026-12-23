//! TBS, TNT and truTV (`tbs.com`, `tntdrama.com`, `trutv.com`: `/shows/<show>/clips/<slug>`,
//! `/shows/<show>/season-<n>/episode-<n>/<slug>`, `/movies/<slug>`, the `/watchtbs|watchtnt|watchtrutv/<feed>`
//! livestreams): the page's Drupal settings list the Turner playlist (the video's NGTV media id) and the tokenizer
//! parameters; the streams come from Turner's NGTV API (a copy of batch 23's code). Videos and livestreams behind a
//! TV-provider sign-in answer LOGIN_REQUIRED (no Adobe Pass). Outside the US the sites redirect to their
//! `international.` pages (GEO_BLOCKED).

use super::common::{ngtv, page, re, set_time};
use crate::extract::util::{host, jnum, jstr, query_param};
use crate::extract::{Chapter, ExtractError, Extracted, Http, Media, Result, Thumbnail};
use serde_json::Value;
use std::sync::OnceLock;

/// (site, path, live) of a link.
fn parts(url: &str) -> Option<(String, String, bool)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"^https?://(?:www\.)?(tbs|tntdrama|trutv)\.com(/(?:(watch(?:tnt|tbs|trutv))|movies|shows/[^/?#]+/(?:clips|season-\d+/episode-\d+))/[^/?#]+)")
        .captures(url)?;
    Some((c[1].to_string(), c[2].to_string(), c.get(3).is_some()))
}

pub fn matches(url: &str) -> bool {
    parts(url).is_some()
}

fn site_name(site: &str) -> &'static str {
    match site {
        "tbs" => "TBS",
        "tntdrama" => "TNT",
        _ => "truTV",
    }
}

fn drupal_settings(html: &str) -> Option<Value> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r#"(?s)<script\b[^>]+\bdata-drupal-selector="drupal-settings-json"[^>]*>(.*?)</script>"#).captures(html)?;
    serde_json::from_str(c[1].trim()).ok()
}

/// The tokenizer parameters in the settings' `ngtv_token_url` query.
fn tokenizer_query(settings: &Value) -> Vec<(String, String)> {
    let Some(u) = jstr(settings, &["ngtv_token_url"]) else { return Vec::new() };
    let Some((_, q)) = u.split_once('?') else { return Vec::new() };
    q.split('&')
        .filter_map(|kv| kv.split_once('='))
        .filter_map(|(k, _)| Some((k.to_string(), query_param(&u, k)?)))
        .collect()
}

fn thumbnails(video: &Value) -> Vec<Thumbnail> {
    static SIZE: OnceLock<regex::Regex> = OnceLock::new();
    video["images"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, i)| i["type"] == "video")
        .filter_map(|(_, i)| {
            let u = jstr(i, &["url"])?;
            let wh = re(&SIZE, r"(\d+)x(\d+)").captures(&u).map(|c| (c[1].parse().ok(), c[2].parse().ok()));
            Some(Thumbnail { width: wh.and_then(|w| w.0), height: wh.and_then(|w| w.1), url: u })
        })
        .collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (site, path, live) = parts(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let name = site_name(&site);
    let (final_url, html) = page(http, url, name).await?;
    if host(&final_url).starts_with("international.") || parts(&final_url).is_none() {
        return Err(ExtractError::new("GEO_BLOCKED", format!("{name}: this site plays only in the US (it redirected elsewhere); try --proxy")));
    }
    let settings = drupal_settings(&html).ok_or_else(|| ExtractError::parse(format!("{name}: no player settings on this page")))?;
    let video = settings["turner_playlist"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|v| live || jstr(v, &["url"]).as_deref() == Some(path.as_str()))
        .ok_or_else(|| ExtractError::unavailable(format!("{name}: no video on this page")))?;
    let media_id = jstr(video, &["mediaID"]).ok_or_else(|| ExtractError::parse(format!("{name}: no media id")))?;
    let auth = live || jstr(video, &["authRequired"]).as_deref() == Some("1") || video["authRequired"].as_u64() == Some(1);
    // A provider-locked stream's token needs an Adobe Pass access token, which dx doesn't get.
    let tv = match ngtv(http, &media_id, &tokenizer_query(&settings), name).await {
        Err(e) if auth && e.code != "GEO_BLOCKED" => {
            return Err(ExtractError::login(format!("{name}: this video needs a TV provider sign-in, which dx doesn't do")))
        }
        other => other?,
    };
    if tv.formats.is_empty() {
        return Err(ExtractError::unavailable(format!("{name}: no stream for this video")));
    }
    let thumbs = thumbnails(video);
    let mut m = Media {
        title: jstr(video, &["title"]).unwrap_or_else(|| media_id.clone()),
        id: media_id,
        extractor: "TBS".into(),
        webpage_url: final_url,
        duration: jnum(video, &["duration"]).or(tv.duration),
        description: jstr(video, &["description"]),
        channel: Some(name.to_string()),
        thumbnail: thumbs.first().map(|t| t.url.clone()),
        thumbnails: thumbs,
        chapters: tv.chapters.iter().map(|(s, e)| Chapter { start_time: *s, end_time: *e, title: String::new() }).collect(),
        formats: tv.formats,
        is_live: Some(live).filter(|l| *l),
        ..Default::default()
    };
    set_time(&mut m, jnum(video, &["created"]).map(|t| t as i64));
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links_and_settings() {
        let p = parts("https://www.tbs.com/shows/american-dad/season-6/episode-12/you-debt-your-life").unwrap();
        assert_eq!(p, ("tbs".into(), "/shows/american-dad/season-6/episode-12/you-debt-your-life".into(), false));
        assert!(matches("http://www.tntdrama.com/shows/the-alienist/clips/monster"));
        assert!(matches("http://www.tntdrama.com/movies/star-wars-a-new-hope"));
        assert_eq!(parts("https://www.trutv.com/watchtrutv/east").unwrap().2, true);
        assert!(!matches("https://www.tbs.com/shows/american-dad"));
        let s = json!({"ngtv_token_url": "https://token.ngtv.io/token?appId=abc&foo=b%20c"});
        assert_eq!(tokenizer_query(&s), vec![("appId".to_string(), "abc".to_string()), ("foo".to_string(), "b c".to_string())]);
        let v = json!({"images": {"a": {"type": "video", "url": "https://i/x_1920x1080.jpg"}, "b": {"type": "show", "url": "https://i/y.jpg"}}});
        let t = thumbnails(&v);
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].width, Some(1920));
        let h = r#"<script type="application/json" data-drupal-selector="drupal-settings-json">{"turner_playlist":[]}</script>"#;
        assert!(drupal_settings(h).unwrap()["turner_playlist"].is_array());
    }
}
