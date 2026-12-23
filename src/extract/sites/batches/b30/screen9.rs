//! Screen9 (`<account>.screen9.tv/media/<id>/...`, `api.screen9.com/embed/<id>`, `play.su.se/media/<id>/...`): the
//! embed page's `var config = {...}` lists the HLS manifest and an MP4 file, signed for this session.

use crate::extract::util::{json_after, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

fn video_id(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    if !matches!(u.scheme(), "http" | "https") {
        return None;
    }
    let h = u.host_str()?.to_ascii_lowercase();
    let ok_host = h == "play.su.se" || {
        let (sub, dom) = h.split_once('.')?;
        !sub.is_empty() && sub.chars().all(|c| c.is_alphanumeric() || c == '_') && matches!(dom, "screen9.tv" | "screen9.com")
    };
    if !ok_host {
        return None;
    }
    let p = path_parts(url);
    match p.as_slice() {
        [k, id, ..] if (k == "embed" || k == "media") && !id.is_empty() => Some(id.clone()),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn src_of(config: &Value, mime: &str) -> Option<String> {
    config["src"].as_array()?.iter().find(|s| s["type"].as_str() == Some(mime)).and_then(|s| s["src"].as_str()).map(str::to_string)
}

fn title_of(config: &Value) -> Option<String> {
    let p = &config["plugins"];
    [&p["title"]["title"], &p["googleAnalytics"]["title"], &p["share"]["mediaTitle"]].iter().find_map(|v| v.as_str().filter(|s| !s.is_empty()).map(str::to_string))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(&format!("https://api.screen9.com/embed/{id}"), &[]).await?;
    let config = json_after(&html, "var config =").ok_or_else(|| ExtractError::parse("Screen9: no player config on the embed page"))?;
    if let Some(e) = config["error"].as_str() {
        return Err(ExtractError::unavailable(format!("Screen9: {}", if e == "error_nexist" { "this media does not exist" } else { e })));
    }
    let mut formats = Vec::new();
    if let Some(u) = src_of(&config, "application/x-mpegURL") {
        formats.push(Format::hls("hls", &u));
    }
    if let Some(u) = src_of(&config, "video/mp4") {
        formats.push(Format::http("mp4", &u, "mp4"));
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Screen9: no stream for this media"));
    }
    Ok(Extracted::Video(Media {
        title: title_of(&config).unwrap_or_else(|| id.clone()),
        id,
        extractor: "Screen9".into(),
        webpage_url: url.to_string(),
        description: config["plugins"]["title"]["description"].as_str().map(str::to_string),
        thumbnail: config["poster"].as_str().map(str::to_string),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links_and_config() {
        assert_eq!(video_id("https://api.screen9.com/embed/8kTNEjvoXGM33dmWwF0uDA").as_deref(), Some("8kTNEjvoXGM33dmWwF0uDA"));
        assert_eq!(
            video_id("https://folkhogskolekanalen.screen9.tv/media/gy35PKLHe-5K29RYHga2bw/ett-starkare-samhalle-en-snabbguide-om-sveriges-folkhogskolor").as_deref(),
            Some("gy35PKLHe-5K29RYHga2bw")
        );
        assert_eq!(video_id("https://play.su.se/media/H1YA0EYNCxiesrSU1kaRBQ/baltic-breakfast").as_deref(), Some("H1YA0EYNCxiesrSU1kaRBQ"));
        assert!(!matches("https://screen9.com/media/x"));
        assert!(!matches("https://api.screen9.com/other/x"));
        let c = json!({"src": [{"src": "https://q/a.m3u8", "type": "application/x-mpegURL"}, {"src": "https://q/a.mp4", "type": "video/mp4"}],
                       "plugins": {"share": {"mediaTitle": "Ett starkare samhälle"}}});
        assert_eq!(src_of(&c, "video/mp4").as_deref(), Some("https://q/a.mp4"));
        assert_eq!(title_of(&c).as_deref(), Some("Ett starkare samhälle"));
    }
}
