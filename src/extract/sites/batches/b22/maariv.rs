//! Maariv's player (`player.maariv.co.il/public/player.html?...media=<id>`), as yt-dlp's Maariv: Walla's media API
//! gives the HLS master and the plain MP4 links.

use super::common::{parse_resolution, rx};
use crate::extract::util::{date_from_unix, jpath, jstr, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

fn id(url: &str) -> Option<String> {
    rx(r"^https?://player\.maariv\.co\.il/public/player\.html\?(?:[^#]+&)?media=(\d+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    id(url).is_some()
}

/// `2023-10-09 11:35:01` (taken as UTC, as yt-dlp's `unified_timestamp` does).
fn timestamp(s: &str) -> Option<i64> {
    unix_from_iso(&format!("{}Z", s.trim().replacen(' ', "T", 1)))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let v = http.get_json(&format!("https://dal.walla.co.il/media/{id}?origin=player.maariv.co.il"), &[]).await?;
    let data = v.get("data").filter(|d| d.is_object()).ok_or_else(|| ExtractError::unavailable("Maariv: no such video"))?;
    let mut formats = Vec::new();
    if let Some(u) = jstr(data, &["video", "url"]).filter(|u| u.starts_with("http")) {
        formats.push(Format::hls("hls", &u));
    }
    let mut seen = std::collections::HashSet::new();
    for s in jpath(data, &["video", "stream_urls"]).and_then(|a| a.as_array()).into_iter().flatten() {
        if let Some(u) = jstr(s, &["stream_url"]).filter(|u| u.starts_with("http") && seen.insert(u.clone())) {
            let (w, h) = parse_resolution(&u);
            let mut f = Format::http("http", &u, "mp4");
            f.width = w;
            f.height = h;
            formats.push(f);
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Maariv: this video has no streams"));
    }
    let ts = jstr(data, &["upload_date"]).and_then(|s| timestamp(&s));
    let duration = jpath(data, &["video", "duration"]).and_then(|d| d.as_f64().or_else(|| d.as_str()?.parse().ok()));
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(data, &["title"]).unwrap_or(id),
        extractor: "maariv.co.il".into(),
        webpage_url: url.to_string(),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration,
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(id("https://player.maariv.co.il/public/player.html?player=maariv-desktop&media=3611585").as_deref(), Some("3611585"));
        assert!(!matches("https://www.maariv.co.il/news/law/Article-1044008"));
        assert_eq!(timestamp("2023-10-09 11:35:01"), Some(1696851301));
    }
}
