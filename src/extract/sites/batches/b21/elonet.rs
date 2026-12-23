//! Elonet (KAVI, the National Audiovisual Institute of Finland, on finna.fi): a film record
//! (`elonet.finna.fi/Record/kavi.elonet_elokuva_<id>`) and its HLS or DASH stream. Many films play only in Finland.

use super::common::search;
use crate::extract::hls;
use crate::extract::util::{html_unescape, jstr, meta};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

fn video_id(url: &str) -> Option<String> {
    crate::extract::util::regex_cached(r"^https?://elonet\.finna\.fi/Record/kavi\.elonet_elokuva_([0-9]+)").ok()?.captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn source(page: &str) -> Option<String> {
    let raw = search(page, &[r#"id='video-data'[^>]+data-video-sources="([^"]+)""#])?;
    let v: Value = serde_json::from_str(&html_unescape(&raw)).ok()?;
    jstr(&v, &["0", "src"])
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http.get_text(url, &[]).await?;
    let src = source(&page).ok_or_else(|| ExtractError::unavailable("Elonet: this film has no online video"))?;
    let mut m = Media {
        id,
        title: meta(&page, &["og:title"]).unwrap_or_default(),
        extractor: "Elonet".into(),
        webpage_url: url.into(),
        description: meta(&page, &["og:description"]),
        thumbnail: meta(&page, &["og:image"]),
        ..Default::default()
    };
    if src.contains(".m3u8") {
        m.formats.push(Format::hls("hls", &src));
        m.subtitles = hls::subtitles(http, &src, &[]).await;
    } else if src.contains(".mpd") {
        m.formats.push(Format::dash("dash", &src));
    } else {
        return Err(ExtractError::unavailable(format!("Elonet: unknown streaming format of {src}")));
    }
    // Films limited to Finland answer 403 on the manifest elsewhere.
    if let Err(e) = http.probe(&src, &[]).await {
        if e.code == "HTTP_FORBIDDEN" {
            return Err(ExtractError::new("GEO_BLOCKED", "Elonet: this film plays only in Finland (try --proxy)"));
        }
    }
    if m.title.is_empty() {
        m.title = m.id.clone();
    }
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_sources() {
        assert_eq!(video_id("https://elonet.finna.fi/Record/kavi.elonet_elokuva_107867").as_deref(), Some("107867"));
        assert!(!matches("https://elonet.finna.fi/Search/Results"));
        let page = r#"<div id='video-data' class="x" data-video-sources="[{&quot;src&quot;:&quot;https://a/b.m3u8&quot;,&quot;type&quot;:&quot;application/x-mpegURL&quot;}]">"#;
        assert_eq!(source(page).as_deref(), Some("https://a/b.m3u8"));
    }
}
