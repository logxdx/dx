//! TVI Player (`tviplayer.iol.pt/video/<id>`, `/programa/<slug>/<id>/video|episodio/<id>`): the page's player options
//! (`opts = {video: [...]}`) give the HLS link, which plays with the `wmsAuthSign` token from IOL's matrix service.

use crate::extract::util::{enc, meta, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn word(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || c == '_')
}

fn video_id(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    if u.host_str()? != "tviplayer.iol.pt" {
        return None;
    }
    let p = path_parts(url);
    let rest: &[String] = match p.first().map(String::as_str) {
        Some("programa") if p.len() >= 5 && p[2].chars().all(|c| c.is_ascii_hexdigit()) => &p[3..],
        _ => &p,
    };
    match rest {
        [kind, id] | [kind, id, ..] if word(kind) && word(id) && kind != "programa" => Some(id.clone()),
        _ => None,
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(url, &[]).await?;
    let data = super::common::js_after(&html, r"\sopts\s*=\s*\{\s*video\s*:\s*\[")
        .ok_or_else(|| ExtractError::unavailable("TVI Player: no video data on this page"))?;
    let video_url = data["videoUrl"].as_str().ok_or_else(|| ExtractError::unavailable("TVI Player: no stream link"))?;
    let (_, token) = http.get_text("https://services.iol.pt/matrix?userId=", &[]).await?;
    let hls = format!("{video_url}?wmsAuthSign={}", enc(token.trim()));
    let num = |v: &serde_json::Value| v.as_f64().or_else(|| v.as_str()?.parse().ok());
    let title = data["title"].as_str().map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).or_else(|| meta(&html, &["og:title"])).unwrap_or_else(|| id.clone());
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title,
        extractor: "TVIPlayer".into(),
        webpage_url: url.to_string(),
        thumbnail: data["cover"].as_str().map(str::to_string).or_else(|| meta(&html, &["og:image"])),
        duration: num(&data["duration"]),
        formats: vec![Format::hls("hls", &hls)],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids() {
        assert_eq!(
            video_id("https://tviplayer.iol.pt/programa/jornal-das-8/53c6b3903004dc006243d0cf/video/61c8e8b90cf2c7ea0f0f71a9").as_deref(),
            Some("61c8e8b90cf2c7ea0f0f71a9")
        );
        assert_eq!(video_id("https://tviplayer.iol.pt/video/62c4131c0cf2f9a86eac06bb").as_deref(), Some("62c4131c0cf2f9a86eac06bb"));
        assert_eq!(video_id("https://tviplayer.iol.pt/programa/para-sempre/61716c360cf2365a5ed894c4/episodio/t1e187").as_deref(), Some("t1e187"));
        assert!(video_id("https://tviplayer.iol.pt/programa/para-sempre/61716c360cf2365a5ed894c4").is_none());
        assert!(video_id("https://tviplayer.iol.pt/").is_none());
    }
}
