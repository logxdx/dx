//! Il Post podcast episodes (`ilpost.it/episodes/<slug>`, which now redirects to `/podcasts/<show>/<slug>/`): the
//! episode's MP3 from the page's Next.js data, or, on the older pages, from the podcast's `checkpodcast` AJAX answer.
//! Subscriber-only episodes answer LOGIN_REQUIRED without the cookies of a subscriber's session.

use super::common::{next_data, page, re};
use crate::extract::util::{date_from_unix, html_unescape, json_after, jnum, jstr, path_parts, host};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;
use std::sync::OnceLock;

fn slug(url: &str) -> Option<String> {
    if host(url) != "ilpost.it" {
        return None;
    }
    let p = path_parts(url);
    match p.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["episodes", slug, ..] => Some(slug.to_string()),
        ["podcasts", _show, slug] => Some(slug.to_string()),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    slug(url).is_some()
}

/// The episode object of the Next.js page data.
fn next_episode(next: &Value) -> Option<&Value> {
    let d = &next["props"]["pageProps"]["data"]["data"]["episode"]["data"];
    d.as_array().and_then(|a| a.first()).or_else(|| d.is_object().then_some(d))
}

fn media(ep: &Value, display_id: &str, series_id: Option<String>, url: &str) -> Result<Media> {
    let id = jstr(ep, &["id"]).unwrap_or_else(|| display_id.to_string());
    let audio = jstr(ep, &["episode_raw_url"]).or_else(|| jstr(ep, &["podcast_raw_url"])).filter(|u| u.starts_with("http"));
    let free = ep["free"].as_bool().or_else(|| jstr(ep, &["access_level"]).map(|a| a == "all")).unwrap_or(true);
    let Some(audio) = audio else {
        if !free {
            return Err(ExtractError::login("Il Post: this episode is for subscribers; pass --cookies from a subscriber's browser session"));
        }
        return Err(ExtractError::unavailable("Il Post: no audio for this episode"));
    };
    let ts = jnum(ep, &["timestamp"]).map(|t| t as i64);
    let desc = jstr(ep, &["description"]).or_else(|| jstr(ep, &["summary"])).or_else(|| jstr(ep, &["content_html"]).map(|h| super::common::clean_html(&h)));
    Ok(Media {
        id,
        title: jstr(ep, &["title"]).map(|t| html_unescape(&t)).unwrap_or_else(|| display_id.to_string()),
        extractor: "IlPost".into(),
        webpage_url: url.to_string(),
        description: desc,
        uploader: jstr(ep, &["parent", "title"]).or_else(|| jstr(ep, &["author"])),
        channel_id: series_id.or_else(|| jstr(ep, &["parent", "id"])),
        thumbnail: jstr(ep, &["image"]).filter(|u| u.starts_with("http")),
        duration: jnum(ep, &["milliseconds"]).map(|ms| ms / 1000.0),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        formats: vec![Format::http("mp3", &audio, "mp3").audio_only("mp3")],
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let display_id = slug(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = page(http, url, "Il Post").await?;
    if let Some(ep) = next_data(&html).as_ref().and_then(next_episode) {
        return Ok(Extracted::Video(media(ep, &display_id, None, url)?));
    }
    // The older pages: `var ilpostpodcast = {...}` and the podcast's AJAX list.
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let start = re(&RE, r"var\s+ilpostpodcast\s*=").find(&html).ok_or_else(|| ExtractError::unavailable("Il Post: no episode on this page"))?;
    let meta = json_after(&html[start.end()..], "").ok_or_else(|| ExtractError::parse("Il Post: unreadable episode data"))?;
    let (episode_id, podcast_id) = (jstr(&meta, &["post_id"]).unwrap_or_default(), jstr(&meta, &["podcast_id"]).unwrap_or_default());
    let ajax = jstr(&meta, &["ajax_url"]).ok_or_else(|| ExtractError::parse("Il Post: no podcast endpoint"))?;
    let cookie = jstr(&meta, &["cookie"]).unwrap_or_default();
    let body = http
        .post_form(&ajax, &[("action", "checkpodcast"), ("cookie", &cookie), ("post_id", &episode_id), ("podcast_id", &podcast_id)], &[])
        .await?;
    let d: Value = serde_json::from_str(&body).map_err(|_| ExtractError::parse("Il Post: unreadable podcast answer"))?;
    let ep = d["data"]["postcastList"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|e| jstr(e, &["id"]).as_deref() == Some(episode_id.as_str()))
        .ok_or_else(|| ExtractError::unavailable("Il Post: episode could not be extracted"))?;
    Ok(Extracted::Video(media(ep, &display_id, Some(podcast_id).filter(|p| !p.is_empty()), url)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links_and_data() {
        assert_eq!(slug("https://www.ilpost.it/episodes/1-avis-akvasas-ka/").as_deref(), Some("1-avis-akvasas-ka"));
        assert_eq!(slug("https://www.ilpost.it/podcasts/l-invasione/1-avis-akvasas-ka/").as_deref(), Some("1-avis-akvasas-ka"));
        assert!(!matches("https://www.ilpost.it/podcasts/l-invasione/"));
        assert!(!matches("https://www.ilpost.it/2024/01/05/invasione-testi/"));
        let next = json!({"props":{"pageProps":{"data":{"data":{"episode":{"data":[{"id":2972047,"title":"1. Avis akvasas ka",
            "episode_raw_url":"https://www.ilpost.it/wp-content/uploads/2023/12/28/1703781217-l-invasione-pt1-v6.mp3",
            "milliseconds":2495000,"timestamp":1703835014,"access_level":"all","parent":{"id":235598,"title":"L'invasione"}}]}}}}}});
        let m = media(next_episode(&next).unwrap(), "x", None, "u").unwrap();
        assert_eq!(m.id, "2972047");
        assert_eq!(m.duration, Some(2495.0));
        assert_eq!(m.upload_date.as_deref(), Some("20231229"));
        assert_eq!(m.channel_id.as_deref(), Some("235598"));
        let locked = json!({"id":1,"title":"t","access_level":"subscriber"});
        assert_eq!(media(&locked, "x", None, "u").unwrap_err().code, "LOGIN_REQUIRED");
    }
}
