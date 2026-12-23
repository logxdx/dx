//! Xinpianchang 新片场 (`xinpianchang.com/a<id>`): the page's Next.js data names the media (`vid`, `appKey`); the
//! media API lists DASH, HLS and progressive MP4 files. The site puts a captcha in front of non-browser clients,
//! which dx answers as BLOCKED.

use super::common::{cap, next_data};
use crate::extract::util::jstr;
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

fn video_id(url: &str) -> Option<String> {
    cap(r"^https?://(?:www\.)?xinpianchang\.com/(a\d+)", url, "")
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// The media API's `resource` as formats.
fn formats_of(res: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    if let Some(u) = jstr(res, &["dash", "url"]).filter(|u| u.starts_with("http")) {
        out.push(Format::dash("dash", &u));
    }
    if let Some(u) = jstr(res, &["hls", "url"]).filter(|u| u.starts_with("http")) {
        out.push(Format::hls("hls", &u));
    }
    for p in res["progressive"].as_array().into_iter().flatten() {
        let Some(u) = jstr(p, &["url"]).filter(|u| u.starts_with("http")) else { continue };
        let w = p["width"].as_u64().map(|x| x as u32);
        let h = p["height"].as_u64().map(|x| x as u32);
        // The server answers 403 without a Range header; dx's downloader always asks for byte ranges.
        let mut f = Format::http(&format!("mp4-{}", h.map(|h| format!("{h}p")).unwrap_or_else(|| out.len().to_string())), &u, "mp4");
        f.width = w;
        f.height = h;
        f.filesize = p["filesize"].as_u64();
        out.push(f);
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(url, &[("Referer", url)]).await?;
    let Some(nd) = next_data(&html) else {
        if html.contains("captcha") || html.contains("验证") {
            return Err(ExtractError::blocked("xinpianchang.com"));
        }
        return Err(ExtractError::parse("Xinpianchang: no page data"));
    };
    let video = &nd["props"]["pageProps"]["detail"]["video"];
    let (vid, key) = match (jstr(video, &["vid"]), jstr(video, &["appKey"])) {
        (Some(v), Some(k)) => (v, k),
        _ => return Err(ExtractError::unavailable("Xinpianchang: this page has no video")),
    };
    let v = http.get_json(&format!("https://mod-api.xinpianchang.com/mod/api/v2/media/{vid}?appKey={key}"), &[("Referer", url)]).await?;
    let d = &v["data"];
    let formats = formats_of(&d["resource"]);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Xinpianchang: no stream for this video"));
    }
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(d, &["title"]).unwrap_or_else(|| id.clone()),
        extractor: "Xinpianchang".into(),
        webpage_url: url.to_string(),
        description: jstr(d, &["description"]).filter(|s| !s.is_empty()),
        duration: d["duration"].as_f64(),
        thumbnail: jstr(d, &["cover"]),
        uploader: jstr(d, &["owner", "username"]),
        uploader_id: d["owner"]["id"].as_i64().map(|n| n.to_string()).or_else(|| jstr(d, &["owner", "id"])),
        tags: d["keywords"].as_array().into_iter().flatten().filter_map(|k| k.as_str().map(str::to_string)).collect(),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parsing() {
        assert_eq!(video_id("https://www.xinpianchang.com/a11779743?from=IndexPick&part=x&index=2").as_deref(), Some("a11779743"));
        assert!(!matches("https://www.xinpianchang.com/u123"));
        let r = serde_json::json!({"hls": {"url": "https://h/x.m3u8"}, "dash": {"url": ""}, "progressive": [{"url": "https://p/1.mp4", "width": 1920, "height": 1080}]});
        let f = formats_of(&r);
        assert_eq!(f.len(), 2);
        assert_eq!(f[1].height, Some(1080));
    }
}
