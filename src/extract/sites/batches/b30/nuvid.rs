//! Nuvid (`nuvid.com/video/<id>`, `m.nuvid.com/video/<id>`; the site now lives on nuvid.org, which is claimed
//! too): the player's `player_config_json` answer gives the title, duration, poster and the MP4 files (lq 360p,
//! hq 720p).

use super::common::{find_all, search_html};
use crate::extract::util::{parse_duration, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};
use serde_json::Value;

fn video_id(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    let h = u.host_str()?.to_ascii_lowercase();
    if !matches!(h.as_str(), "www.nuvid.com" | "m.nuvid.com" | "www.nuvid.org" | "m.nuvid.org" | "nuvid.org") {
        return None;
    }
    let p = path_parts(url);
    match p.as_slice() {
        [v, id, ..] if v == "video" && !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()) => Some(id.clone()),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// The files of a config answer, as (format id, height, url).
fn files(cfg: &Value) -> Vec<(String, Option<u32>, String)> {
    let Some(map) = cfg["files"].as_object() else { return Vec::new() };
    let mut out: Vec<(String, Option<u32>, String)> = map
        .iter()
        .filter_map(|(q, u)| {
            let u = u.as_str().filter(|u| u.starts_with("http"))?;
            let (id, h) = match q.as_str() {
                "lq" => ("360p".to_string(), Some(360)),
                "hq" => ("720p".to_string(), Some(720)),
                "4k" => ("2160p".to_string(), Some(2160)),
                other => (other.to_string(), None),
            };
            Some((id, h, u.to_string()))
        })
        .collect();
    out.sort_by_key(|f| f.1.unwrap_or(0));
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    // nuvid.com only redirects to nuvid.org now (and resets some TLS clients), so ask nuvid.org directly.
    let base = "https://www.nuvid.org";
    let api = format!("{base}/player_config_json/?vid={id}&aid=0&domain_id=0&embed=0&check_speed=0");
    // Without these two headers the endpoint answers `[]`.
    let cfg = http
        .get_json(
            &api,
            &[("Accept", "application/json, text/javascript, */*; q = 0.01"), ("Content-Type", "application/x-www-form-urlencoded; charset=utf-8")],
        )
        .await?;
    if !cfg.is_object() {
        return Err(ExtractError::unavailable(format!("Nuvid: video {id} not found")));
    }
    let formats: Vec<Format> = files(&cfg)
        .into_iter()
        .map(|(fid, h, u)| {
            let mut f = Format::http(&fid, &u, "mp4");
            f.height = h;
            f
        })
        .collect();
    if formats.is_empty() {
        return Err(ExtractError::unavailable(format!("Nuvid: video {id} has no files")));
    }
    let page = http.get_text(&format!("{base}/video/{id}"), &[]).await.map(|(_, b)| b).unwrap_or_default();
    let title = cfg["title"]
        .as_str()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .or_else(|| search_html(&page, &[r#"<span\s[^>]*?\btitle\s*=\s*"([^"]+)"\s*>"#, r#"class\s*=\s*"title_thumb">([^<]+)</span"#]))
        .unwrap_or_else(|| format!("Nuvid video {id}"));
    let duration = cfg["duration"]
        .as_str()
        .and_then(parse_duration)
        .or_else(|| cfg["duration"].as_f64())
        .or_else(|| cfg["duration_format"].as_str().and_then(parse_duration));
    let mut thumbnails: Vec<Thumbnail> = find_all(&page, r#"<div\s+class\s*=\s*"video-tmb-wrap"\s*>\s*<img\s+src\s*=\s*"([^"]+)"\s*/>"#)
        .into_iter()
        .filter(|u| u.starts_with("http"))
        .map(|url| Thumbnail { url, width: None, height: None })
        .collect();
    let poster = cfg["poster"].as_str().filter(|u| u.starts_with("http")).map(str::to_string);
    if let Some(p) = &poster {
        thumbnails.push(Thumbnail { url: p.clone(), width: None, height: None });
    }
    Ok(Extracted::Video(Media {
        id,
        title,
        extractor: "Nuvid".into(),
        webpage_url: url.to_string(),
        duration,
        thumbnail: poster,
        thumbnails,
        age_limit: Some(18),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links_and_files() {
        assert_eq!(video_id("https://www.nuvid.com/video/6513023/italian-babe").as_deref(), Some("6513023"));
        assert_eq!(video_id("https://m.nuvid.com/video/6523263").as_deref(), Some("6523263"));
        assert_eq!(video_id("http://m.nuvid.com/video/6415801/").as_deref(), Some("6415801"));
        assert_eq!(video_id("https://www.nuvid.org/video/6513023/italian-babe").as_deref(), Some("6513023"));
        assert!(!matches("https://www.nuvid.com/videos/popular"));
        assert!(!matches("https://notnuvid.com/video/1"));
        let cfg = json!({"files": {"hq": "https://x/hq.mp4", "lq": "https://x/lq.mp4", "4k": ""}});
        let f = files(&cfg);
        assert_eq!(f.len(), 2);
        assert_eq!((f[0].0.as_str(), f[0].1), ("360p", Some(360)));
        assert_eq!(f[1].2, "https://x/hq.mp4");
    }
}
