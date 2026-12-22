//! AcFun videos (`acfun.cn/v/ac<id>`, `ac<id>_<part>` for one part of a multi-part upload, `m.acfun.cn/v/?ac=<id>`):
//! the page's `window.videoInfo` holds the HLS playlist of each quality (`ksPlayJson`).

use crate::extract::util::{date_from_unix, host, jnum, jstr, json_after, path_parts, query_param};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use crate::http_dl::stream::plan::SINGLE_VARIANT_ID;
use serde_json::Value;

const REFERER: &str = "https://www.acfun.cn/";

/// The page id (`35457073`, or `35457073_2` for part 2).
fn video_id(url: &str) -> Option<String> {
    if host(url) != "acfun.cn" {
        return None;
    }
    let p = path_parts(url);
    let id = match p.as_slice() {
        [v, ac] if v == "v" => ac.strip_prefix("ac")?.to_string(),
        // The mobile page: `m.acfun.cn/v/?ac=<id>`.
        [v] if v == "v" => query_param(url, "ac")?,
        _ => return None,
    };
    let ok = !id.is_empty() && id.chars().all(|c| c.is_ascii_digit() || c == '_') && id.starts_with(|c: char| c.is_ascii_digit());
    ok.then_some(id)
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// The HLS playlist of each quality in `ksPlayJson`.
fn formats_of(current: &Value) -> Vec<Format> {
    let Some(play) = current["ksPlayJson"].as_str().and_then(|s| serde_json::from_str::<Value>(s).ok()) else { return vec![] };
    let mut out = Vec::new();
    for set in play["adaptationSet"].as_array().into_iter().flatten() {
        for r in set["representation"].as_array().into_iter().flatten() {
            let Some(u) = jstr(r, &["url"]) else { continue };
            let label = jstr(r, &["qualityType"]).or_else(|| jstr(r, &["qualityLabel"])).unwrap_or_else(|| format!("{}", out.len()));
            let mut f = Format::hls(&label, &u).header("Referer", REFERER);
            // Each quality is its own media playlist: no master to read sizes from, so keep what the page says.
            f.variant_id = Some(SINGLE_VARIANT_ID.to_string());
            f.width = jnum(r, &["width"]).map(|x| x as u32);
            f.height = jnum(r, &["height"]).map(|x| x as u32);
            f.fps = jnum(r, &["frameRate"]).filter(|x| *x > 0.0);
            f.tbr = jnum(r, &["avgBitrate"]);
            if let Some(c) = jstr(r, &["codecs"]).filter(|c| !c.is_empty()) {
                let (v, a) = crate::extract::util::split_codecs(&c);
                f.vcodec = v;
                f.acodec = a;
            }
            if !out.iter().any(|o: &Format| o.url == f.url) {
                out.push(f);
            }
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let page = format!("https://www.acfun.cn/v/ac{id}");
    let (_, html) = http.get_text(&page, &[("Referer", REFERER)]).await?;
    let info = json_after(&html, "window.videoInfo =").ok_or_else(|| {
        if html.contains("window.pageInfo") || html.contains("视频不存在") {
            ExtractError::unavailable("AcFun: this video was removed or does not exist")
        } else {
            ExtractError::parse("AcFun page without video data")
        }
    })?;
    let current = &info["currentVideoInfo"];
    let formats = formats_of(current);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("AcFun: this video has no playable stream (it may still be processing, or be removed)"));
    }
    let mut title = jstr(&info, &["title"]).unwrap_or_else(|| format!("ac{id}"));
    let parts = info["videoList"].as_array().cloned().unwrap_or_default();
    if parts.len() > 1 {
        if let Some((n, p)) = parts.iter().enumerate().find(|(_, p)| p["id"].to_string().trim_matches('"') == current["id"].to_string().trim_matches('"')) {
            title = format!("{title} P{:02} {}", n + 1, jstr(p, &["title"]).unwrap_or_default()).trim().to_string();
        }
    }
    let ts = jnum(&info, &["createTimeMillis"]).map(|t| (t / 1000.0) as i64);
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title,
        extractor: "acfun".into(),
        webpage_url: page,
        uploader: jstr(&info, &["user", "name"]),
        uploader_id: jstr(&info, &["user", "id"]).or_else(|| jstr(&info, &["user", "href"])),
        description: jstr(&info, &["description"]).filter(|d| !d.is_empty()),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jnum(current, &["durationMillis"]).or_else(|| jnum(&info, &["durationMillis"])).map(|d| d / 1000.0),
        view_count: jnum(&info, &["viewCount"]).map(|x| x as u64),
        like_count: jnum(&info, &["likeCount"]).map(|x| x as u64),
        thumbnail: jstr(&info, &["coverUrl"]),
        tags: info["tagList"].as_array().into_iter().flatten().filter_map(|t| jstr(t, &["name"])).collect(),
        formats,
        http_headers: [("Referer".to_string(), REFERER.to_string())].into_iter().collect(),
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ids() {
        assert_eq!(video_id("https://www.acfun.cn/v/ac35457073"), Some("35457073".into()));
        assert_eq!(video_id("https://www.acfun.cn/v/ac35468952_2"), Some("35468952_2".into()));
        assert!(matches("https://m.acfun.cn/v/?ac=35457073"));
        assert_eq!(video_id("https://www.acfun.cn/v/list1/index.htm"), None);
        assert!(!matches("https://www.acfun.cn/bangumi/aa6002917"));
    }

    #[test]
    fn play_json() {
        let play = json!({"adaptationSet": [{"representation": [
            {"url": "https://x/1080.m3u8", "qualityType": "1080p", "width": 1920, "height": 1080, "avgBitrate": 3303, "codecs": "avc1.640032,mp4a.40.2"},
            {"url": "https://x/720.m3u8", "qualityType": "720p", "width": 1280, "height": 720}
        ]}]});
        let current = json!({"ksPlayJson": play.to_string()});
        let f = formats_of(&current);
        assert_eq!(f.len(), 2);
        assert_eq!(f[0].format_id, "1080p");
        assert_eq!(f[0].height, Some(1080));
        assert_eq!(f[0].vcodec.as_deref(), Some("avc1.640032"));
        assert_eq!(f[1].vcodec, None);
    }
}
