//! STV Player (`player.stv.tv/episode/<id>/...`, `/video/<id>/...`): the page's Next.js data (or STV's player API)
//! gives the programme's Brightcove video, played by dx's Brightcove extractor with STV's description, duration and
//! captions. STV plays only in the UK (the API answers "Resource is unavailable" elsewhere); DRM programmes answer
//! DRM_PROTECTED.

use super::common::{brightcove_link, brightcove_media, get_status, next_data, re};
use crate::extract::util::{jnum, jstr};
use crate::extract::{ExtractError, Extracted, Http, Result, Subtitle};
use serde_json::Value;
use std::sync::OnceLock;

/// (`episodes` or `shortform`, id).
fn video(url: &str) -> Option<(&'static str, String)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"^https?://player\.stv\.tv/(episode|video)/([a-z0-9]{4})").captures(url)?;
    Some((if &c[1] == "episode" { "episodes" } else { "shortform" }, c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    video(url).is_some()
}

/// The API path and cached answer the page carries, if any.
fn from_page(props: &Value) -> (Option<String>, Option<Value>) {
    if let Some(cache) = props["initialReduxState"]["playerApiCache"].as_object() {
        if let Some((k, v)) = cache.iter().find(|(k, _)| k.starts_with("/episodes/") || k.starts_with("/shortform/")) {
            return (Some(k.clone()), Some(v.clone()));
        }
    }
    (None, None)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (kind, id) = video(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let props = match get_status(http, url, &[]).await {
        Ok((200, _, html)) => next_data(&html).map(|d| d["props"].clone()).unwrap_or(Value::Null),
        _ => Value::Null,
    };
    let (path, cached) = from_page(&props);
    let path = path.unwrap_or_else(|| format!("/{kind}/{}", jstr(&props, &["pageProps", "episodeId"]).unwrap_or_else(|| id.clone())));
    let mut result = cached.map(|c| c["results"].clone()).filter(|r| r.is_object());
    if result.is_none() {
        let (status, r) = http.get_json_status(&format!("https://player.api.stv.tv/v1{path}"), &[]).await?;
        if r["success"].as_bool() == Some(false) || status >= 400 {
            let msg = jstr(&r, &["reason", "message"]).unwrap_or_else(|| format!("the API answered {status}"));
            return Err(if status == 403 || msg.contains("unavailable") {
                ExtractError::new("GEO_BLOCKED", format!("STV Player: {msg} (STV plays only in the UK; try --proxy)"))
            } else {
                ExtractError::unavailable(format!("STV Player: {msg}"))
            });
        }
        result = Some(r["results"].clone());
    }
    let result = result.unwrap_or(Value::Null);
    let video = &result["video"];
    let vid = jstr(video, &["id"]).or_else(|| jnum(video, &["id"]).map(|n| (n as u64).to_string())).ok_or_else(|| ExtractError::unavailable("STV Player: no video"))?;
    let programme = &result["programme"];
    if programme["drmEnabled"].as_bool() == Some(true) {
        return Err(ExtractError::drm("STV Player"));
    }
    let mut m = brightcove_media(http, &brightcove_link("1486976045", "default", &vid)).await?;
    m.webpage_url = url.into();
    m.description = jstr(&result, &["summary"]).or(m.description);
    m.duration = jnum(video, &["length"]).map(|l| l / 1000.0).or(m.duration);
    m.view_count = jnum(&result, &["views"]).map(|v| v as u64).or(m.view_count);
    m.channel = jstr(programme, &["name"]).or_else(|| jstr(programme, &["shortName"]));
    for (ext, u) in result["_subtitles"].as_object().into_iter().flatten() {
        if let Some(u) = u.as_str() {
            let ext = if ext == "webvtt" { "vtt" } else { ext.as_str() };
            m.subtitles.entry("en".into()).or_default().push(Subtitle { url: u.into(), ext: ext.into(), name: None });
        }
    }
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links_and_cache() {
        assert_eq!(video("https://player.stv.tv/video/4gwd/emmerdale/60-seconds-on-set-with-laura-norton/"), Some(("shortform", "4gwd".into())));
        assert_eq!(video("https://player.stv.tv/episode/4125/jennifer-saunders-memory-lane"), Some(("episodes", "4125".into())));
        assert!(!matches("https://player.stv.tv/summary/emmerdale"));
        let props = json!({"initialReduxState":{"playerApiCache":{"/other":{},"/shortform/4gwd":{"results":{"video":{"id":"5333973339001"}}}}}});
        let (p, c) = from_page(&props);
        assert_eq!(p.as_deref(), Some("/shortform/4gwd"));
        assert_eq!(c.unwrap()["results"]["video"]["id"], "5333973339001");
    }
}
