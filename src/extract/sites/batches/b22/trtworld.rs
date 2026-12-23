//! TRT World videos (`trtworld.com/video/<show>/<slug>-<id>`), as yt-dlp's TrtWorld: the page's Nuxt data lists the
//! website and OTT renditions (HLS, or an MP4 under the same key), else a YouTube id. (TRT World has since moved its
//! pages to `/article/<id>` and the `/video/` links answer 404.)

use super::common::{nuxt_data, rx};
use crate::extract::util::{date_from_unix, jstr, unix_from_iso, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

fn id(url: &str) -> Option<String> {
    rx(r"^https?://www\.trtworld\.com/video/[\w-]+/[\w-]+-(\d+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    id(url).is_some()
}

/// The formats of `platforms.website` and `platforms.ott` (`metadata.hls_url` / `metadata.url`).
fn formats(platforms: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    for p in ["website", "ott"] {
        for k in ["hls_url", "url"] {
            let Some(u) = jstr(platforms, &[p, "metadata", k]).filter(|u| u.starts_with("http")) else { continue };
            if out.iter().any(|f: &Format| f.url == u) {
                continue;
            }
            let n = out.len();
            if url_ext(&u).as_deref() == Some("m3u8") {
                out.push(Format::hls(&format!("hls-{n}"), &u));
            } else {
                let ext = url_ext(&u).unwrap_or_else(|| "mp4".into());
                out.push(Format::http(&format!("http-{n}"), &u, &ext));
            }
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (final_url, page) = http.get_text(url, &[]).await?;
    let nuxt = nuxt_data(&page).ok_or_else(|| ExtractError::parse("TRT World: no Nuxt data in the page"))?;
    let platforms = nuxt
        .pointer("/videoData/content/platforms")
        .or_else(|| nuxt.pointer("/data/videoData/content/platforms"))
        .ok_or_else(|| ExtractError::parse("TRT World: no video data in the page"))?;
    let formats = formats(platforms);
    if formats.is_empty() {
        if let Some(yt) = jstr(platforms, &["youtube", "metadata", "youtubeId"]) {
            return Ok(Extracted::Url { url: format!("https://www.youtube.com/watch?v={yt}") });
        }
        return Err(ExtractError::unavailable("TRT World: no video found"));
    }
    let pick = |path: &[&str]| ["website", "ott"].iter().find_map(|p| jstr(platforms, &[&[*p][..], path].concat()));
    let ts = pick(&["published", "date"]).and_then(|s| unix_from_iso(&s));
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: pick(&["fields", "title", "text"]).unwrap_or(id),
        extractor: "trtworld".into(),
        webpage_url: final_url,
        description: pick(&["fields", "description", "text"]),
        thumbnail: pick(&["fields", "thumbnail", "url"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(id("https://www.trtworld.com/video/news/turkiye-switches-to-sustainable-tourism-16067690").as_deref(), Some("16067690"));
        assert!(matches("https://www.trtworld.com/video/one-offs/frames-from-anatolia-recreating-a-james-bond-scene-in-istanbuls-grand-bazaar-14541780"));
        assert!(!matches("https://www.trtworld.com/article/04f4ed2a1128"));
    }

    #[test]
    fn platform_formats() {
        let p = serde_json::json!({
            "website": {"metadata": {"hls_url": "https://cdn.trt/x/master.m3u8"}},
            "ott": {"metadata": {"url": "https://cdn.trt/x/file.mp4", "hls_url": "https://cdn.trt/x/master.m3u8"}}
        });
        let f = formats(&p);
        assert_eq!(f.len(), 2);
        assert_eq!(f[1].ext, "mp4");
    }
}
