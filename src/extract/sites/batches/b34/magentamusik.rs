//! MagentaMusik concerts (`magentamusik.de/<slug>-<id>`): the page's player config names the asset; Telekom's VOD
//! client API maps it to the video id and the player data, whose SMIL lists the HLS. Expired concerts have no player
//! ("Zu spät"): VIDEO_UNAVAILABLE.

use super::common::{attrs, media, rx, search};
use crate::extract::util::{json_after, jstr, ju64, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Result};
use serde_json::Value;

const API: &str = "https://wcps.t-online.de/cvss/magentamusic/vodclient/v2";

fn slug(url: &str) -> Option<String> {
    search(url, &[r"^https?://(?:www\.)?magentamusik\.de/([^/?#]+)"])
}

pub fn matches(url: &str) -> bool {
    slug(url).is_some()
}

/// The `src` links of a SMIL document's media elements.
fn smil_formats(smil: &str) -> Vec<Format> {
    let mut out: Vec<Format> = Vec::new();
    for t in rx(r"(?is)<(?:media|video|audio|ref)\b[^>]*>").find_iter(smil) {
        let Some(src) = attrs(t.as_str()).get("src").filter(|s| s.starts_with("http")).cloned() else { continue };
        if out.iter().any(|f| f.url == src) {
            continue;
        }
        let ext = url_ext(&src).unwrap_or_default();
        out.push(match ext.as_str() {
            "m3u8" => Format::hls("hls", &src),
            "mpd" => Format::dash("dash", &src),
            _ => Format::http(if ext.is_empty() { "mp4" } else { &ext }, &src, if ext.is_empty() { "mp4" } else { &ext }),
        });
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let display = slug(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http.get_text(url, &[]).await?;
    let cfg: Value = json_after(&page, r#"data-js-element="o-video-player__config">"#).ok_or_else(|| ExtractError::unavailable("MagentaMusik: no video found (it may have expired)"))?;
    let asset = jstr(&cfg, &["assetId"]).ok_or_else(|| ExtractError::parse("MagentaMusik: no asset id"))?;
    let details = http.get_json(&format!("{API}/assetdetails/58938/{asset}"), &[]).await?;
    let video_id = details["content"]["partnerInformation"]
        .as_array()
        .into_iter()
        .flatten()
        .find_map(|p| jstr(p, &["reference"]))
        .ok_or_else(|| ExtractError::parse("MagentaMusik: unable to extract the video id"))?;
    let vod = http.get_json(&format!("{API}/player/58935/{video_id}/Main%20Movie"), &[]).await?;
    let feature = &vod["content"]["feature"];
    let smil_url = feature["representations"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|r| r["contentPackages"].as_array().cloned().unwrap_or_default())
        .find_map(|c| jstr(&c, &["media", "href"]).filter(|u| u.starts_with("http")))
        .ok_or_else(|| ExtractError::unavailable("MagentaMusik: no stream for this concert"))?;
    let (_, smil) = http.get_text(&smil_url, &[]).await?;
    let formats = smil_formats(&smil);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("MagentaMusik: no stream for this concert"));
    }
    let md = &feature["metadata"];
    let title = jstr(md, &["title"]).unwrap_or_else(|| display.clone());
    let mut m = media("MagentaMusik", &video_id, &title, url);
    m.formats = formats;
    m.description = jstr(md, &["longDescription"]).or_else(|| jstr(md, &["fullDescription"]));
    m.duration = ju64(md, &["runtimeInSeconds"]).map(|d| d as f64);
    m.tags = jstr(md, &["mainGenre"]).into_iter().collect();
    m.thumbnail = jstr(&cfg, &["poster"]);
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_smil() {
        assert_eq!(slug("https://www.magentamusik.de/marty-friedman-woa-2023-9208205928595409235").as_deref(), Some("marty-friedman-woa-2023-9208205928595409235"));
        let s = r#"<smil><body><seq><media id="1" clipBegin="" src="https://streaming.magentamusik.de/vod/WW/x/hd/index.m3u8"><param name="subsystem" value="HLS" /></media></seq></body></smil>"#;
        let f = smil_formats(s);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].protocol, crate::extract::Protocol::M3u8);
    }
}
