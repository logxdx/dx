//! FilmOn: on-demand titles (`filmon.com/vod/view/<id>-...`, `filmon:<id>`: a film's HLS streams, or a series'
//! episodes) and channels (`filmon.com/tv/<alias or id>`, `/channel/...`: live HLS, or a VOD channel's stream).

use super::common::{get_json_status, re};
use crate::extract::util::{jnum, jstr};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Thumbnail};
use std::sync::OnceLock;

fn vod_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^(?:https?://(?:www\.)?filmon\.com/vod/view/|filmon:)(\d+)").captures(url).map(|c| c[1].to_string())
}

fn channel_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?filmon\.com/(?:tv|channel)/([a-z0-9-]+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    vod_id(url).is_some() || channel_id(url).is_some()
}

fn quality(q: &str) -> i32 {
    match q {
        "low" => 0,
        "high" => 1,
        _ => -1,
    }
}

async fn vod(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let (status, d) = get_json_status(http, &format!("https://www.filmon.com/api/vod/movie?id={id}"), &[]).await?;
    if status >= 400 || d["response"].is_null() {
        let why = jstr(&d, &["reason"]).unwrap_or_else(|| format!("answered {status}"));
        return Err(ExtractError::unavailable(format!("FilmOn said: {why}")));
    }
    let r = &d["response"];
    let title = jstr(r, &["title"]).unwrap_or(id.to_string());
    let description = jstr(r, &["description"]).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    if r["type_id"].as_i64() == Some(1) {
        let entries = r["episodes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|e| e.as_u64().map(|n| n.to_string()).or_else(|| e.as_str().map(str::to_string)))
            .map(|e| Entry { url: format!("https://www.filmon.com/vod/view/{e}"), id: Some(e), ..Default::default() })
            .collect();
        return Ok(Extracted::Playlist(Playlist { id: id.into(), title, extractor: "FilmOn".into(), webpage_url: url.into(), uploader: None, entries }));
    }
    let mut formats = Vec::new();
    for (fid, s) in r["streams"].as_object().into_iter().flatten() {
        let Some(u) = jstr(s, &["url"]) else { continue };
        let mut f = Format::hls(fid, &u);
        f.preference = Some(quality(&jstr(s, &["quality"]).unwrap_or_default()));
        formats.push(f);
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("FilmOn: no stream for this title"));
    }
    let poster = &r["poster"];
    let mut thumbnails: Vec<Thumbnail> = poster["thumbs"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(_, t)| t)
        .chain(std::iter::once(poster))
        .filter_map(|t| Some(Thumbnail { url: jstr(t, &["url"])?, width: jnum(t, &["width"]).map(|w| w as u32), height: jnum(t, &["height"]).map(|h| h as u32) }))
        .collect();
    thumbnails.sort_by_key(|t| t.width.unwrap_or(0));
    Ok(Extracted::Video(Media {
        id: id.into(),
        title,
        extractor: "FilmOn".into(),
        webpage_url: url.into(),
        description,
        duration: jnum(r, &["duration"]),
        thumbnail: thumbnails.last().map(|t| t.url.clone()),
        thumbnails,
        formats,
        ..Default::default()
    }))
}

async fn channel(http: &Http, url: &str, alias: &str) -> Result<Extracted> {
    let (status, d) = get_json_status(http, &format!("https://www.filmon.com/api-v2/channel/{alias}"), &[]).await?;
    if status >= 400 || d["data"].is_null() {
        let why = jstr(&d, &["message"]).unwrap_or_else(|| format!("answered {status}"));
        return Err(ExtractError::unavailable(format!("FilmOn channel said: {why}")));
    }
    let c = &d["data"];
    let id = jstr(c, &["id"]).unwrap_or(alias.to_string());
    let is_live = !c["is_vod"].as_bool().unwrap_or(false) && !c["is_vox"].as_bool().unwrap_or(false);
    let mut formats = Vec::new();
    for s in c["streams"].as_array().into_iter().flatten() {
        let Some(u) = jstr(s, &["url"]) else { continue };
        let q = jstr(s, &["quality"]).unwrap_or_else(|| "hls".into());
        let mut f = Format::hls(&q, &u);
        f.preference = Some(quality(&q));
        formats.push(f);
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("FilmOn: no stream for this channel"));
    }
    let thumbnails = [("logo", 56, 28), ("big_logo", 106, 106), ("extra_big_logo", 300, 300)]
        .iter()
        .map(|(n, w, h)| Thumbnail { url: format!("https://static.filmon.com/assets/channels/{id}/{n}.png"), width: Some(*w), height: Some(*h) })
        .collect::<Vec<_>>();
    Ok(Extracted::Video(Media {
        title: jstr(c, &["title"]).unwrap_or(id.clone()),
        id,
        extractor: "FilmOnChannel".into(),
        webpage_url: url.into(),
        description: jstr(c, &["description"]),
        is_live: Some(is_live),
        thumbnail: thumbnails.last().map(|t| t.url.clone()),
        thumbnails,
        formats,
        ..Default::default()
    }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(id) = vod_id(url) {
        return vod(http, url, &id).await;
    }
    let alias = channel_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    channel(http, url, &alias).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(vod_id("https://www.filmon.com/vod/view/24869-0-plan-9-from-outer-space").as_deref(), Some("24869"));
        assert_eq!(vod_id("filmon:2825").as_deref(), Some("2825"));
        assert_eq!(channel_id("http://www.filmon.com/tv/sports-haters").as_deref(), Some("sports-haters"));
        assert_eq!(channel_id("https://www.filmon.com/channel/filmon-sports").as_deref(), Some("filmon-sports"));
        assert_eq!(channel_id("https://www.filmon.com/tv/2894").as_deref(), Some("2894"));
        assert!(!matches("https://www.filmon.com/"));
    }
}
