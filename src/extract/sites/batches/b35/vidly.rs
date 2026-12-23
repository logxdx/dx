//! Vid.ly (Qumu: `vid.ly/<id>`, `vid.ly/<id>/embed`, `s.vid.ly/embeded.html?link=<id>`): the embed script passes the
//! player setup to `initCallback({...})`; a JW Player setup is read as such, the Vidly player's gives MP4s plus the
//! HLS ladder on the CDN.

use super::common::{js_object_at, jw_media, re};
use crate::extract::util::jstr;
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use std::sync::OnceLock;

fn video_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:vid\.ly/|(?:s\.)?vid\.ly/embeded\.html\?(?:[^#]+&)?link=)(\w+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some_and(|id| id != "embeded")
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, script) = http.get_text(&format!("https://vid.ly/{id}/embed"), &[("Referer", "https://vid.ly/")]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("Vid.ly: no such video"),
        _ => e,
    })?;
    // The script defines `function initCallback(json)` before it calls `initCallback({...})`.
    let player = script
        .match_indices("initCallback(")
        .find_map(|(i, m)| js_object_at(&script, i + m.len()))
        .ok_or_else(|| ExtractError::parse("Vid.ly: no player setup"))?;
    let kind = jstr(&player, &["player"]).unwrap_or_default();
    if kind.starts_with("jwplayer") {
        let mut m = jw_media(&player["config"], &id, "Vidly", url, "https://vid.ly/")?;
        m.id = id;
        return Ok(Extracted::Video(m));
    }
    if !kind.starts_with("vidly") {
        return Err(ExtractError::parse(format!("Vid.ly: unknown player type {kind:?}")));
    }
    let ext = jstr(&player, &["config", "type"]).and_then(|t| crate::extract::util::mime_ext(&t).map(str::to_string)).unwrap_or_else(|| "mp4".into());
    let mut formats = Vec::new();
    for (key, fid) in [("source", "sd"), ("source_hd", "hd")] {
        if let Some(u) = jstr(&player, &["config", key]).filter(|u| u.starts_with("http")) {
            formats.push(Format::http(&format!("http-{fid}"), &u, &ext));
        }
    }
    formats.push(Format::hls("hls", &format!("https://d3fenhwk93s16g.cloudfront.net/{id}/hls.m3u8")));
    Ok(Extracted::Video(Media { title: id.clone(), id, extractor: "Vidly".into(), webpage_url: url.into(), formats, ..Default::default() }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(video_id("https://vid.ly/2i3o9j/embed").as_deref(), Some("2i3o9j"));
        assert_eq!(video_id("http://s.vid.ly/embeded.html?link=jw_test&new=1&autoplay=true").as_deref(), Some("jw_test"));
        assert_eq!(video_id("https://vid.ly/7x0e6l").as_deref(), Some("7x0e6l"));
        assert!(!matches("https://vid.ly/embeded.html"));
    }
}
