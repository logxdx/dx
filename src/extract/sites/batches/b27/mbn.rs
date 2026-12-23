//! MBN 매일방송 (`mbn.co.kr/vod/programContents/preview[list]/<prog>/<n>/<id>`): the VOD player's JSON lists each
//! quality's HLS link; the stream-auth endpoint signs each (CloudFront policy) before use.

use super::common::cap;
use crate::extract::util::{abs_url, enc, jstr};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

fn content_id(url: &str) -> Option<String> {
    cap(r"^https?://(?:www\.)?mbn\.co\.kr/vod/programContents/preview(?:list)?/\d+/\d+/(\d+)", url, "")
}

pub fn matches(url: &str) -> bool {
    content_id(url).is_some()
}

/// A quality's playlist link as the whole-stream manifest the auth endpoint signs.
fn manifest(u: &str) -> String {
    crate::extract::util::regex_cached(r"/(?:chunk|play)list(?:_pd\d+)?\.m3u8").map(|r| r.replace(u, "/manifest.m3u8").into_owned()).unwrap_or_else(|_| u.to_string())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = content_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(url, &[]).await?;
    let cls = cap(r#""\?content_cls_cd=(\d+)&"#, &html, "").unwrap_or_else(|| "20".into());
    let (_, body) = http
        .get_text(&format!("https://www.mbn.co.kr/player/mbnVodPlayer_2020.mbn?content_cls_cd={cls}&content_id={id}&relay_type=1"), &[])
        .await?;
    let info: serde_json::Value = serde_json::from_str(body.trim()).map_err(|_| ExtractError::parse("MBN: the player data is not JSON"))?;
    let mut formats = Vec::new();
    for m in info["movie_list"].as_array().into_iter().flatten() {
        let Some(u) = jstr(m, &["url"]).filter(|u| u.starts_with("http") || u.starts_with("//")) else { continue };
        let (_, signed) = http.get_text(&format!("https://www.mbn.co.kr/player/mbnStreamAuth_new_vod.mbn?vod_url={}", enc(&manifest(&u))), &[]).await?;
        let signed = signed.trim();
        if !(signed.starts_with("http") || signed.starts_with("//")) {
            continue;
        }
        let name = jstr(m, &["name"]).unwrap_or_else(|| formats.len().to_string());
        let mut f = Format::hls(&format!("hls-{name}"), &abs_url(signed));
        f.height = name.parse().ok();
        formats.push(f);
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("MBN: no stream for this video (it may need an MBN account)"));
    }
    let date = jstr(&info, &["bcast_date"]).map(|d| d.replace('.', "")).filter(|d| d.len() == 8);
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(&info, &["movie_title"]).unwrap_or_else(|| id.clone()),
        extractor: "MBN".into(),
        webpage_url: url.to_string(),
        duration: jstr(&info, &["play_sec"]).and_then(|s| s.parse().ok()),
        upload_date: date,
        thumbnail: jstr(&info, &["movie_start_Img"]).map(|t| abs_url(&t)),
        tags: jstr(&info, &["prog_nm"]).into_iter().collect(),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(content_id("https://mbn.co.kr/vod/programContents/previewlist/861/5433/1276155").as_deref(), Some("1276155"));
        assert_eq!(content_id("https://www.mbn.co.kr/vod/programContents/preview/952/6088/1054797?next=1").as_deref(), Some("1054797"));
        assert!(!matches("https://www.mbn.co.kr/vod/"));
        assert_eq!(manifest("//h/x.mp4/playlist_pd180000.m3u8"), "//h/x.mp4/manifest.m3u8");
        assert_eq!(manifest("//h/x.mp4/chunklist.m3u8"), "//h/x.mp4/manifest.m3u8");
    }
}
