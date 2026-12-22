//! Caltrans traffic cameras (`cwwp2.dot.ca.gov/vm/loc/<district>/<camera>.htm`): the camera's live HLS stream, read
//! from the page's script variables.

use super::common::search;
use crate::extract::util::{host, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

pub fn matches(url: &str) -> bool {
    camera_id(url).is_some()
}

fn camera_id(url: &str) -> Option<String> {
    let h = host(url);
    if !(h == "ca.gov" || h.ends_with(".ca.gov")) {
        return None;
    }
    let p = path_parts(url);
    match p.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["vm", "loc", _, file] => {
            let id = file.strip_suffix(".htm")?;
            (!id.is_empty() && id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')).then(|| id.to_string())
        }
        _ => None,
    }
}

fn var(html: &str, name: &str) -> Option<String> {
    search(html, &[&format!(r#"{name}\s*=\s*"([^"]+)""#)])
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = camera_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page, html) = http.get_text(url, &[]).await?;
    let stream = var(&html, "videoStreamURL").ok_or_else(|| ExtractError::unavailable("Caltrans: this camera has no video stream"))?;
    let title = match (var(&html, "routePlace"), var(&html, "locationName")) {
        (Some(r), Some(l)) => format!("{r} : {l}"),
        (r, l) => r.or(l).unwrap_or_else(|| id.clone()),
    };
    let f = Format::hls("hls", &stream);
    Ok(Extracted::Video(Media {
        id,
        title,
        extractor: "caltrans".into(),
        webpage_url: page,
        thumbnail: var(&html, "posterURL"),
        is_live: Some(true),
        formats: vec![f],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_vars() {
        assert_eq!(camera_id("https://cwwp2.dot.ca.gov/vm/loc/d3/hwy50at24th.htm").as_deref(), Some("hwy50at24th"));
        assert!(camera_id("https://cwwp2.dot.ca.gov/vm/iframemap.htm").is_none());
        assert!(camera_id("https://example.com/vm/loc/d3/x.htm").is_none());
        let h = "var routePlace=\"US-50 : Sacramento\";\n\t\t\tvar videoStreamURL=\"https://wzmedia.dot.ca.gov/D3/x.stream/playlist.m3u8\";";
        assert_eq!(var(h, "routePlace").as_deref(), Some("US-50 : Sacramento"));
        assert_eq!(var(h, "videoStreamURL").as_deref(), Some("https://wzmedia.dot.ca.gov/D3/x.stream/playlist.m3u8"));
    }
}
