//! HSE (home shopping, `hse.de`): a product's presentation video (`/dpl/p/product/<id>`) and a TV show's recording
//! (`/dpl/c/tv-shows/<id>`), from the page's `window.__REDUX_DATA__`: an HLS stream (and an MP4 when the page has one).

use super::common::{get_status, re};
use crate::extract::util::{date_from_unix, json_after, jstr, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;
use std::sync::OnceLock;

/// (is a show, id).
fn target(url: &str) -> Option<(bool, String)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"^https?://(?:www\.)?hse\.de/dpl/(?:(c/tv-shows)|p/product)/([0-9]+)").captures(url)?;
    Some((c.get(1).is_some(), c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    target(url).is_some()
}

fn formats(sources: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    for s in sources.as_array().into_iter().flatten() {
        let Some(u) = jstr(s, &["url"]).filter(|u| u.starts_with("http")) else { continue };
        match jstr(s, &["mimetype"]).as_deref() {
            Some("application/x-mpegURL") => out.push(Format::hls("hls", &u)),
            Some("video/mp4") => out.push(Format::http("mp4", &u, "mp4")),
            _ => {}
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (is_show, id) = target(url).ok_or_else(|| ExtractError::unsupported(url))?;
    // A product or show that's gone still answers a 404 page with the store's data.
    let (_, _, html) = get_status(http, url, &[]).await?;
    let data = json_after(&html, "window.__REDUX_DATA__").ok_or_else(|| ExtractError::unavailable("HSE: page not found"))?;
    let mut m = if is_show {
        let show = &data["tvShowPage"]["tvShow"];
        let ts = match (jstr(show, &["date"]), jstr(show, &["hour"])) {
            (Some(d), Some(h)) => unix_from_iso(&format!("{d} {h}:00:00")),
            _ => None,
        };
        static CH: OnceLock<regex::Regex> = OnceLock::new();
        let channel = jstr(show, &["actionFieldText"]).and_then(|t| re(&CH, r"tvShow \| ([A-Z0-9]+)_").captures(&t).map(|c| c[1].to_string()));
        Media {
            title: jstr(show, &["title"]).unwrap_or_else(|| id.clone()),
            timestamp: ts,
            upload_date: ts.map(date_from_unix),
            thumbnail: jstr(&data, &["tvShowPage", "tvShowVideo", "poster"]).or_else(|| jstr(&data, &["tvShowVideo", "poster"])),
            channel,
            uploader: jstr(show, &["presenter"]),
            formats: formats(&data["tvShowPage"]["tvShowVideo"]["sources"]),
            ..Default::default()
        }
    } else {
        let video = &data["productContent"]["productContent"]["videos"][0];
        Media {
            title: jstr(&data, &["productDetail", "product", "name", "short"]).unwrap_or_else(|| id.clone()),
            thumbnail: jstr(video, &["poster"]),
            duration: video["duration"].as_f64(),
            uploader: jstr(&data, &["productDetail", "product", "brand", "brandName"]),
            formats: formats(&video["sources"]),
            ..Default::default()
        }
    };
    if m.formats.is_empty() {
        return Err(ExtractError::unavailable("HSE: no video found"));
    }
    m.id = id;
    m.extractor = if is_show { "HSEShow" } else { "HSEProduct" }.into();
    m.webpage_url = url.to_string();
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links_and_sources() {
        assert_eq!(target("https://www.hse.de/dpl/c/tv-shows/505350"), Some((true, "505350".into())));
        assert_eq!(target("https://www.hse.de/dpl/p/product/408630"), Some((false, "408630".into())));
        assert_eq!(target("https://www.hse.de/dpl/c/tv-shows"), None);
        let s = json!([{"mimetype":"application/x-mpegURL","url":"https://h/a.m3u8"},{"mimetype":"video/mp4","url":"https://h/a.mp4"},{"mimetype":"x","url":"https://h/b"}]);
        let f = formats(&s);
        assert_eq!(f.len(), 2);
        assert_eq!(f[0].format_id, "hls");
    }
}
