//! AcFun videos (`acfun.cn/v/ac<id>`, `ac<id>_<part>` for one part of a multi-part upload, `m.acfun.cn/v/?ac=<id>`):
//! the page's `window.videoInfo` holds the HLS playlist of each quality (`ksPlayJson`). Bangumi episodes
//! (`acfun.cn/bangumi/aa<id>[_<n>_<n>][?ac=<n>]`) carry the same play JSON in `window.bangumiData`.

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

/// A bangumi episode's id (`aa6002917_36188_1745457`), with `__<n>` for the `?ac=<n>` extra video of the page.
fn bangumi_id(url: &str) -> Option<String> {
    if host(url) != "acfun.cn" {
        return None;
    }
    let p = path_parts(url);
    let id = match p.as_slice() {
        [b, aa] if b == "bangumi" => aa.clone(),
        _ => return None,
    };
    let digits = id.strip_prefix("aa")?;
    if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit() || c == '_') {
        return None;
    }
    Some(match query_param(url, "ac").filter(|a| !a.is_empty()) {
        Some(ac) => format!("{id}__{ac}"),
        None => id,
    })
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some() || bangumi_id(url).is_some()
}

/// A bangumi (anime/series) episode page: `window.bangumiData` holds the episode's play JSON (or, for `?ac=<n>`,
/// the page's extra video in `hlVideoInfo`), and `window.bangumiList` the episode list for the episode number.
async fn extract_bangumi(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let (_, html) = http.get_text(url, &[("Referer", REFERER)]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("AcFun: this bangumi episode was removed or does not exist"),
        _ => e,
    })?;
    let data = json_after(&html, "window.bangumiData =")
        .or_else(|| json_after(&html, "window.bangumiData="))
        .ok_or_else(|| ExtractError::unavailable("AcFun: this bangumi page has no video data"))?;
    let extra = id.contains("__");
    let current = if extra { &data["hlVideoInfo"] } else { &data["currentVideoInfo"] };
    let formats = formats_of(current);
    if formats.is_empty() {
        if data["bangumiPaymentType"]["value"].as_i64().is_some_and(|v| v != 0) {
            return Err(ExtractError::login("AcFun: this bangumi episode is paid content"));
        }
        return Err(ExtractError::unavailable("AcFun: this bangumi episode has no playable stream"));
    }
    let title = if extra { jstr(current, &["title"]) } else { jstr(&data, &["showTitle"]) }.unwrap_or_else(|| id.to_string());
    let ts = jnum(current, &["uploadTime"]).or_else(|| jnum(current, &["createTimeMillis"])).map(|t| (t / 1000.0) as i64);
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title: title.trim().to_string(),
        extractor: "AcFunBangumi".into(),
        webpage_url: url.to_string(),
        thumbnail: if extra { None } else { jstr(&data, &["image"]) },
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jnum(current, &["durationMillis"]).map(|d| d / 1000.0),
        formats,
        http_headers: [("Referer".to_string(), REFERER.to_string())].into_iter().collect(),
        ..Default::default()
    }))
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
    if let Some(id) = bangumi_id(url) {
        return extract_bangumi(http, url, &id).await;
    }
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
        assert_eq!(video_id("https://www.acfun.cn/bangumi/aa6002917"), None);
    }

    #[test]
    fn bangumi_ids() {
        assert_eq!(bangumi_id("https://www.acfun.cn/bangumi/aa6002917_36188_1745457?ac=2"), Some("aa6002917_36188_1745457__2".into()));
        assert_eq!(bangumi_id("https://www.acfun.cn/bangumi/aa5023171_36188_1750645"), Some("aa5023171_36188_1750645".into()));
        assert_eq!(bangumi_id("https://www.acfun.cn/bangumi/aa6147910"), Some("aa6147910".into()));
        assert!(matches("https://www.acfun.cn/bangumi/aa6002917"));
        assert_eq!(bangumi_id("https://www.acfun.cn/bangumilist"), None);
        assert_eq!(bangumi_id("https://www.acfun.cn/v/ac35457073"), None);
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
