//! Canal Alpha (`canalalpha.ch/play/<show>/<kind>/<id>/<slug>`): the media API (`api.canalalpha.ch/v1/media/<id>`)
//! gives the MP4 files and the HLS and DASH manifests.

use super::common::clean_html;
use crate::extract::util::{jnum, jstr, path_parts, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

fn video_id(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    if u.host_str()?.trim_start_matches("www.") != "canalalpha.ch" {
        return None;
    }
    match path_parts(url).as_slice() {
        [p, _, _, id, ..] if p == "play" && !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()) => Some(id.clone()),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn media(d: &Value, id: &str, url: &str) -> Result<Media> {
    let mut formats = Vec::new();
    for v in d["video"]["mp4"].as_array().into_iter().flatten() {
        let Some(u) = jstr(v, &["$url"]).filter(|u| u.starts_with("http")) else { continue };
        let h = jnum(v, &["res", "height"]).map(|x| x as u32);
        let mut f = Format::http(&format!("mp4-{}", h.map(|h| format!("{h}p")).unwrap_or_else(|| formats.len().to_string())), &u, "mp4");
        f.width = jnum(v, &["res", "width"]).map(|x| x as u32);
        f.height = h;
        formats.push(f);
    }
    if let Some(u) = jstr(d, &["video", "manifests", "hls"]) {
        formats.push(Format::hls("hls", &u));
    }
    if let Some(u) = jstr(d, &["video", "manifests", "dash"]) {
        formats.push(Format::dash("dash", &u));
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Canal Alpha: no video for this item"));
    }
    let ts = ["webPublishAt", "featuredAt", "diffusionDate"].iter().find_map(|k| jstr(d, &[k]).and_then(|t| unix_from_iso(&t)));
    Ok(Media {
        id: id.to_string(),
        title: jstr(d, &["title"]).map(|t| t.trim().to_string()).unwrap_or_else(|| id.to_string()),
        extractor: "CanalAlpha".into(),
        webpage_url: url.to_string(),
        description: ["longDesc", "shortDesc"].iter().find_map(|k| jstr(d, &[k]).and_then(|t| clean_html(&t))),
        duration: jnum(d, &["video", "duration"]),
        timestamp: ts,
        upload_date: ts.map(crate::extract::util::date_from_unix),
        formats,
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let v = http.get_json(&format!("https://api.canalalpha.ch/v1/media/{id}"), &[]).await?;
    Ok(Extracted::Video(media(&v["data"], &id, url)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(video_id("https://www.canalalpha.ch/play/le-journal/episode/24520/jeudi-28-octobre-2021").as_deref(), Some("24520"));
        assert_eq!(video_id("https://www.canalalpha.ch/play/le-journal/topic/33500/encore-des-mesures-deconomie-dans-le-jura").as_deref(), Some("33500"));
        assert!(!matches("https://www.canalalpha.ch/play/le-journal/"));
    }

    #[test]
    fn parse() {
        let v: Value = serde_json::from_str(r#"{"title":" Encore ","shortDesc":"<p>Le</p>","webPublishAt":"2024-04-11T16:30:00.000000Z","video":{"duration":105,"manifests":{"hls":"https://p/m.m3u8","dash":"https://p/m.mpd"},"mp4":[{"$url":"https://p/a.mp4","res":{"width":1920,"height":1080}}]}}"#).unwrap();
        let m = media(&v, "33500", "u").unwrap();
        assert_eq!(m.title, "Encore");
        assert_eq!(m.formats.len(), 3);
        assert_eq!(m.timestamp, Some(1712853000));
        assert_eq!(m.description.as_deref(), Some("Le"));
    }
}
