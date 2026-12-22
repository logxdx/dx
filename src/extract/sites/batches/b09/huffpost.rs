//! HuffPost Live segments (`live.huffingtonpost.com/r/segment/<show>/<id>`, `embed.live.huffingtonpost.com/
//! HPLEmbedPlayer/?segmentId=<id>`) from the segment API: HLS and MP4/audio sources. HuffPost Live closed in 2016, so
//! these links are mostly archival.

use crate::extract::util::{host, jstr, parse_duration, path_parts, query_param, unix_from_iso, date_from_unix, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};
use serde_json::Value;

fn segment_id(url: &str) -> Option<String> {
    if !matches!(host(url).as_str(), "live.huffingtonpost.com" | "embed.live.huffingtonpost.com") {
        return None;
    }
    let p = path_parts(url);
    let id = match p.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["r", "segment", _, id, ..] => id.to_string(),
        ["HPLEmbedPlayer", ..] => query_param(url, "segmentId")?,
        _ => return None,
    };
    let hex: String = id.chars().take_while(|c| c.is_ascii_hexdigit()).collect();
    (!hex.is_empty()).then_some(hex)
}

pub fn matches(url: &str) -> bool {
    segment_id(url).is_some()
}

fn formats(data: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    for group in ["live", "live_again"] {
        let Some(m) = data["sources"][group].as_object() else { continue };
        for (key, u) in m {
            let Some(u) = u.as_str() else { continue };
            match url_ext(u).as_deref() {
                Some("m3u8") => out.push(Format::hls("hls", u)),
                Some("f4m") => {}
                _ => {
                    let mut f = Format::http(&key.replace('/', "."), u, "mp4");
                    if key.starts_with("audio/") {
                        f.vcodec = Some("none".into());
                    }
                    out.push(f);
                }
            }
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = segment_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let r = http.get_json(&format!("http://embed.live.huffingtonpost.com/api/segments/{id}.json"), &[]).await?;
    let data = &r["data"];
    let formats = formats(data);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("HuffPost Live: no streams for this segment"));
    }
    let date = jstr(data, &["schedule", "starts_at"]).or_else(|| jstr(data, &["segment_start_date_time"])).and_then(|d| unix_from_iso(&d)).map(date_from_unix);
    let thumbnails: Vec<Thumbnail> = data["images"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(_, u)| {
            let u = u.as_str()?;
            let res = u.rsplit('-').next()?.split('.').next()?;
            let (w, h) = res.split_once('x')?;
            Some(Thumbnail { url: u.to_string(), width: w.parse().ok(), height: h.parse().ok() })
        })
        .collect();
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(data, &["title"]).unwrap_or(id),
        extractor: "huffpost".into(),
        webpage_url: url.to_string(),
        description: jstr(data, &["description"]),
        duration: jstr(data, &["running_time"]).and_then(|d| parse_duration(&d)),
        upload_date: date,
        thumbnail: thumbnails.last().map(|t| t.url.clone()),
        thumbnails,
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_sources() {
        assert_eq!(segment_id("http://live.huffingtonpost.com/r/segment/legalese-it/52dd3e4b02a7602131000677").as_deref(), Some("52dd3e4b02a7602131000677"));
        assert_eq!(segment_id("http://embed.live.huffingtonpost.com/HPLEmbedPlayer/?segmentId=52dd3e4b02a7602131000677").as_deref(), Some("52dd3e4b02a7602131000677"));
        assert!(!matches("https://www.huffpost.com/entry/x"));
        let d = serde_json::json!({"sources": {"live": {"video/mp4": "http://a/b.mp4", "audio/mp3": "http://a/b.mp3"}, "live_again": {"hls": "http://a/b.m3u8"}}});
        let f = formats(&d);
        assert_eq!(f.len(), 3);
        assert!(f.iter().any(|f| f.format_id == "audio.mp3" && f.vcodec.as_deref() == Some("none")));
    }
}
