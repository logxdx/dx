//! Xigua Video (西瓜视频, `ixigua.com/<n>`, `ixigua.com/video/<n>`): the page's `_SSR_HYDRATED_DATA` lists the
//! renditions (combined files, and DASH-style video-only and audio-only files), each link base64-encoded. Without
//! cookies the site answers with ByteDance's JavaScript challenge, which dx doesn't run: pass `--cookies` from a
//! browser session that opened ixigua.com.

use super::common::{cap, element_by_id, js_to_json};
use super::toutiao::bytedance_cookie;
use crate::extract::util::{base64_decode, jnum, jstr, ju64};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

fn video_id(url: &str) -> Option<String> {
    cap(r"^https?://(?:\w+\.)?ixigua\.com/(?:video/)?(\d+)", url, "")
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn hydrated(page: &str) -> Option<Value> {
    let js = element_by_id(page, "SSR_HYDRATED_DATA")?;
    let js = js.trim().trim_start_matches("window._SSR_HYDRATED_DATA=").trim_end_matches(';');
    serde_json::from_str(js).ok().or_else(|| serde_json::from_str(&js_to_json(js)).ok())
}

fn formats(resource: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    // `videoResource` holds one object per player kind (normal, dash, ...).
    for res in resource.as_object().into_iter().flat_map(|o| o.values()) {
        for (list, kind) in [(&res["video_list"], 0), (&res["dynamic_video"]["dynamic_video_list"], 1), (&res["dynamic_video"]["dynamic_audio_list"], 2)] {
            let items: Vec<&Value> = match list {
                Value::Array(a) => a.iter().collect(),
                Value::Object(o) => o.values().collect(),
                _ => continue,
            };
            for m in items {
                let Some(enc) = jstr(m, &["main_url"]) else { continue };
                let Some(u) = base64_decode(&enc).and_then(|b| String::from_utf8(b).ok()).filter(|u| u.starts_with("http")) else { continue };
                let id = jstr(m, &["quality_type"]).or_else(|| jnum(m, &["quality_type"]).map(|q| q.to_string())).unwrap_or_else(|| out.len().to_string());
                let mut f = Format::http(&id, &u, if kind == 2 { "m4a" } else { "mp4" });
                f.width = jnum(m, &["vwidth"]).map(|x| x as u32);
                f.height = jnum(m, &["vheight"]).map(|x| x as u32);
                f.fps = jnum(m, &["fps"]);
                f.filesize = ju64(m, &["size"]);
                f.vcodec = jstr(m, &["codec_type"]);
                match kind {
                    1 => f.acodec = Some("none".into()),
                    2 => f.vcodec = Some("none".into()),
                    _ => {}
                }
                out.push(f);
            }
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let page_url = format!("https://www.ixigua.com/{id}");
    let ck = bytedance_cookie(http, &page_url, 1768, "www.ixigua.com").await;
    let headers: Vec<(&str, &str)> = ck.as_deref().map(|c| vec![("Cookie", c)]).unwrap_or_default();
    let (_, page) = http.get_text(&page_url, &headers).await?;
    let Some(data) = hydrated(&page) else {
        if page.contains("_$jsvmprt") || page.contains("byted_acrawler") {
            return Err(ExtractError::blocked("ixigua.com"));
        }
        return Err(ExtractError::parse("Xigua: no SSR_HYDRATED_DATA in the page"));
    };
    let v = &data["anyVideo"]["gidInformation"]["packerData"]["video"];
    let formats = formats(&v["videoResource"]);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Xigua: this video has no playable file"));
    }
    let ts = jnum(v, &["video_publish_time"]).map(|t| t as i64);
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(v, &["title"]).unwrap_or_else(|| id.clone()),
        extractor: "Ixigua".into(),
        webpage_url: page_url,
        description: jstr(v, &["video_abstract"]),
        like_count: ju64(v, &["video_like_count"]),
        view_count: ju64(v, &["video_watch_count"]),
        duration: jnum(v, &["duration"]),
        tags: jstr(v, &["tag"]).into_iter().collect(),
        uploader: jstr(v, &["user_info", "name"]),
        uploader_id: jstr(v, &["user_info", "user_id"]).or_else(|| jnum(v, &["user_info", "user_id"]).map(|n| (n as u64).to_string())),
        timestamp: ts,
        upload_date: ts.map(crate::extract::util::date_from_unix),
        formats,
        http_headers: [("Referer".to_string(), "https://www.ixigua.com/".to_string())].into(),
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls_and_formats() {
        assert_eq!(video_id("https://www.ixigua.com/6996881461559165471").as_deref(), Some("6996881461559165471"));
        assert_eq!(video_id("https://www.ixigua.com/6996881461559165471?x=1").as_deref(), Some("6996881461559165471"));
        assert_eq!(video_id("https://www.ixigua.com/video/6996881461559165471/").as_deref(), Some("6996881461559165471"));
        assert!(video_id("https://www.ixigua.com/home/123").is_none());
        let res = json!({"normal": {
            "video_list": {"video_1": {"main_url": "aHR0cHM6Ly92L2E=", "vheight": 720, "quality_type": 10}},
            "dynamic_video": {"dynamic_audio_list": [{"main_url": "aHR0cHM6Ly92L2I="}]}
        }});
        let f = formats(&res);
        assert_eq!(f.len(), 2);
        assert_eq!(f[0].url, "https://v/a");
        assert_eq!(f[0].format_id, "10");
        assert!(f[1].is_audio_only());
    }
}
