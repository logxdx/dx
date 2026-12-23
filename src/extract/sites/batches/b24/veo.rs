//! Veo sports match recordings (`app.veo.co/matches/<slug>`): the match API and its video renditions.

use crate::extract::util::{date_from_unix, host, jnum, jstr, ju64, mime_ext, path_parts, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

fn match_id(url: &str) -> Option<String> {
    if host(url) != "app.veo.co" {
        return None;
    }
    let p = path_parts(url);
    match p.as_slice() {
        [m, id, ..] if m == "matches" && !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') => Some(id.clone()),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    match_id(url).is_some()
}

/// The renditions, except the panorama configuration stream (MPEG-TS) and panoramas the CDN doesn't have.
fn formats(videos: &Value) -> Vec<(Format, bool)> {
    let mut out = Vec::new();
    for v in videos.as_array().into_iter().flatten() {
        let Some(u) = jstr(v, &["url"]).filter(|u| u.starts_with("http")) else { continue };
        let mime = jstr(v, &["mime_type"]).unwrap_or_default();
        if mime == "video/mp2t" {
            continue;
        }
        let height = ju64(v, &["height"]).map(|n| n as u32);
        let render = jstr(v, &["render_type"]);
        let id = match (&render, height) {
            (Some(r), Some(h)) => format!("{r}-{h}p"),
            _ => format!("f{}", out.len()),
        };
        let mut f = Format::http(&id, &u, mime_ext(&mime).unwrap_or("mp4"));
        f.width = ju64(v, &["width"]).map(|n| n as u32);
        f.height = height;
        f.tbr = jnum(v, &["bit_rate"]).map(|b| (b / 1000.0).round());
        out.push((f, render.as_deref() == Some("panorama")));
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = match_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let nf = |e: ExtractError| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("Veo: no such match"),
        "HTTP_FORBIDDEN" => ExtractError::login("Veo: this match is private (try --cookies)"),
        _ => e,
    };
    let meta = http.get_json(&format!("https://app.veo.co/api/app/matches/{id}"), &[]).await.map_err(nf)?;
    let videos = http.get_json(&format!("https://app.veo.co/api/app/matches/{id}/videos"), &[]).await.map_err(nf)?;
    let mut list = Vec::new();
    for (f, panorama) in formats(&videos) {
        // Veo lists a panorama even when none was rendered.
        if panorama && http.probe(&f.url, &[]).await.is_err() {
            continue;
        }
        list.push(f);
    }
    if list.is_empty() {
        return Err(ExtractError::unavailable("Veo: this match has no published video"));
    }
    let ts = jstr(&meta, &["created"]).and_then(|t| unix_from_iso(&t));
    Ok(Extracted::Video(Media {
        title: jstr(&meta, &["title"]).unwrap_or_else(|| id.clone()),
        webpage_url: format!("https://app.veo.co/matches/{id}/"),
        id,
        extractor: "Veo".into(),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        view_count: ju64(&meta, &["view_count"]),
        duration: jnum(&meta, &["duration"]),
        thumbnail: jstr(&meta, &["thumbnail"]),
        formats: list,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(match_id("https://app.veo.co/matches/20201027-last-period/").as_deref(), Some("20201027-last-period"));
        assert_eq!(match_id("https://app.veo.co/matches/20220313-2022-03-13_u15m-plsjq-vs-csl/").as_deref(), Some("20220313-2022-03-13_u15m-plsjq-vs-csl"));
        assert_eq!(match_id("https://app.veo.co/"), None);
    }

    #[test]
    fn parse() {
        let v = serde_json::json!([{"url": "https://c/x.ts", "mime_type": "video/mp2t"},
            {"url": "https://c/a.mp4", "mime_type": "video/mp4", "height": 1080, "width": 1920, "render_type": "standard", "bit_rate": 4000000},
            {"url": "https://c/p.mp4", "mime_type": "video/mp4", "height": 1080, "render_type": "panorama"}]);
        let f = formats(&v);
        assert_eq!(f.len(), 2);
        assert_eq!(f[0].0.format_id, "standard-1080p");
        assert_eq!(f[0].0.tbr, Some(4000.0));
        assert!(f[1].1);
    }
}
