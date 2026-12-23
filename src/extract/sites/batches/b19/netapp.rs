//! NetApp TV (`media.netapp.com/video-detail/<uuid>/<slug>`, `media.netapp.com/collection/<uuid>`): the site's API
//! names the Brightcove video; dx's Brightcove extractor plays it, with the title and description NetApp gives.

use crate::extract::sites::brightcove;
use crate::extract::util::{date_from_unix, jstr, path_parts, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Entry, Http, Playlist, Result};
use serde_json::Value;

const BC: &str = "https://players.brightcove.net/6255154784001/default_default/index.html?videoId=";

fn parse(url: &str) -> Option<(bool, String)> {
    let u = url::Url::parse(url).ok()?;
    if !matches!(u.scheme(), "http" | "https") || u.host_str() != Some("media.netapp.com") {
        return None;
    }
    let p = path_parts(url);
    let id = p.get(1)?;
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase() || c == '-') {
        return None;
    }
    match p[0].as_str() {
        "video-detail" => Some((false, id.clone())),
        "collection" => Some((true, id.clone())),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    parse(url).is_some()
}

/// The Brightcove video id in a detail answer's `Player` section.
fn player_video(d: &Value) -> Option<String> {
    d["sections"].as_array()?.iter().find(|s| s["type"] == "Player").and_then(|s| jstr(s, &["video"]))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (collection, id) = parse(url).ok_or_else(|| ExtractError::unsupported(url))?;
    if collection {
        let d = http.get_json(&format!("https://api.media.netapp.com/client/collection/{id}"), &[]).await?;
        let entries = d["items"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|it| {
                let bc = jstr(it, &["brightcoveVideoId"])?;
                Some(Entry { url: format!("{BC}{bc}"), id: Some(bc), title: jstr(it, &["name"]), ..Default::default() })
            })
            .collect();
        return Ok(Extracted::Playlist(Playlist {
            title: jstr(&d, &["name"]).unwrap_or_else(|| id.clone()),
            id,
            extractor: "NetAppCollection".into(),
            webpage_url: url.to_string(),
            entries,
            ..Default::default()
        }));
    }
    let d = http.get_json(&format!("https://api.media.netapp.com/client/detail/{id}"), &[]).await?;
    let bc = player_video(&d).ok_or_else(|| ExtractError::unavailable("NetApp: no video on this page"))?;
    let detail = d["sections"].as_array().and_then(|a| a.iter().find(|s| s["type"] == "VideoDetail")).cloned().unwrap_or_default();
    let mut ex = brightcove::extract(http, &format!("{BC}{bc}")).await?;
    if let Extracted::Video(m) = &mut ex {
        if let Some(t) = jstr(&detail, &["name"]) {
            m.title = t;
        }
        if let Some(desc) = jstr(&detail, &["description"]) {
            m.description = Some(desc);
        }
        if let Some(ts) = jstr(&detail, &["createdAt"]).and_then(|s| unix_from_iso(&s)) {
            m.timestamp = Some(ts);
            m.upload_date = Some(date_from_unix(ts));
        }
        m.webpage_url = url.to_string();
    }
    Ok(ex)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls_and_sections() {
        assert_eq!(
            parse("https://media.netapp.com/video-detail/da25fc01-82ad-5284-95bc-26920200a222/seamless-storage-for-modern-kubernetes-deployments"),
            Some((false, "da25fc01-82ad-5284-95bc-26920200a222".into()))
        );
        assert_eq!(parse("https://media.netapp.com/collection/9820e190-f2a6-47ac-9c0a-98e5e64234a4").map(|p| p.0), Some(true));
        assert!(parse("https://media.netapp.com/search/x").is_none());
        assert!(parse("https://www.netapp.com/video-detail/da25fc01").is_none());
        let d = json!({"sections":[{"type":"VideoDetail","name":"T"},{"type":"Player","video":"1843620950167202073"}]});
        assert_eq!(player_video(&d).as_deref(), Some("1843620950167202073"));
    }
}
