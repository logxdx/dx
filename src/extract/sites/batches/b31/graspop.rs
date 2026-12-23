//! Graspop Metal Meeting VOD (`vod.graspop.be/<lang>/<id>/<slug>/`): the concert's HLS stream from Proximus's
//! festival video centre. The VOD site now redirects to VRT MAX and the Proximus API answers 502, so this is kept for
//! links that come back.

use crate::extract::util::{jstr, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

fn video_id(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    if u.host_str()? != "vod.graspop.be" {
        return None;
    }
    match path_parts(url).as_slice() {
        [lang, id, ..] if lang.len() == 2 && lang.chars().all(|c| c.is_ascii_lowercase()) && !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()) => {
            Some(id.clone())
        }
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn media(id: &str, v: &Value, url: &str) -> Result<Media> {
    let src = jstr(v, &["source", "assetUri"]).ok_or_else(|| ExtractError::unavailable("Graspop: no stream for this concert"))?;
    // yt-dlp asks for the manifest over plain HTTP: the HTTPS host sends an incomplete certificate chain.
    let src = match src.strip_prefix("https://") {
        Some(rest) => format!("http://{rest}"),
        None => src,
    };
    Ok(Media {
        id: id.to_string(),
        title: jstr(v, &["name"]).unwrap_or_else(|| id.to_string()),
        extractor: "Graspop".into(),
        webpage_url: url.to_string(),
        thumbnail: jstr(v, &["source", "poster"]).filter(|u| u.starts_with("http")),
        formats: vec![Format::hls("hls", &src)],
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let v = http.get_json(&format!("https://tv.proximus.be/MWC/videocenter/festivals/{id}/stream"), &[]).await?;
    Ok(Extracted::Video(media(&id, &v, url)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(video_id("https://vod.graspop.be/fr/101556/thy-art-is-murder-concert/").as_deref(), Some("101556"));
        assert!(!matches("https://www.graspop.be/fr/101556/"));
        assert!(!matches("https://vod.graspop.be/fr/abc/"));
    }

    #[test]
    fn parse() {
        let v: Value = serde_json::from_str(r#"{"name":"Thy Art Is Murder","source":{"assetUri":"https://x.pickx.be/a.m3u8","poster":"https://cdn-mds.pickx.be/p.jpg"}}"#).unwrap();
        let m = media("101556", &v, "u").unwrap();
        assert_eq!(m.title, "Thy Art Is Murder");
        assert_eq!(m.formats[0].url, "http://x.pickx.be/a.m3u8");
    }
}
