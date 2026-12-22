//! YuJa videos shared publicly (`<tenant>.video.yuja.com/V/Video?v=<id>&node=<node>&a=<code>`, also `<tenant>.yuja.com`):
//! the player's `VideoJSON` call gives the video's source key and a content token, and `VideoSource` signs an HLS
//! link for each recorded stream (camera, screen). Both calls carry the cookies the page set. Videos limited to
//! signed-in users answer LOGIN_REQUIRED.

use crate::extract::util::{enc, host, jnum, jstr, meta, origin, path_parts, query_param};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};
use serde_json::Value;

pub fn matches(url: &str) -> bool {
    let h = host(url);
    (h == "yuja.com" || h.ends_with(".yuja.com"))
        && path_parts(url).iter().map(|s| s.to_ascii_lowercase()).collect::<Vec<_>>() == ["v", "video"]
        && query_param(url, "v").is_some_and(|v| v.chars().all(|c| c.is_ascii_digit()))
        && query_param(url, "node").is_some()
}

/// The formats of a `VideoSource` answer, the first stream preferred.
fn stream_formats(src: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    for (i, s) in src["streams"].as_array().into_iter().flatten().enumerate() {
        let map = &s["typeAndVideoSourceMap"];
        let id = if i == 0 { String::new() } else { format!("-{i}") };
        let note = if s["isScreenCapture"].as_bool() == Some(true) { "screen" } else { "camera" };
        let mut push = |mut f: Format| {
            f.format_note = Some(note.into());
            f.preference = Some(-(i as i32) * 10);
            if s["hasAudioCodec"].as_bool() == Some(false) {
                f.acodec = Some("none".into());
            }
            if s["isAudioOnly"].as_bool() == Some(true) {
                f.vcodec = Some("none".into());
            }
            out.push(f);
        };
        if let Some(u) = jstr(map, &["HLS", "fileURL"]).filter(|u| u.starts_with("http")) {
            push(Format::hls(&format!("hls{id}"), &u));
        }
        if let Some(u) = jstr(map, &["MP4", "fileURL"]).filter(|u| u.starts_with("http")) {
            push(Format::http(&format!("mp4{id}"), &u, "mp4"));
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (url, _) = crate::extract::util::unsmuggle_referer(url);
    let (v, node) = match (query_param(&url, "v"), query_param(&url, "node")) {
        (Some(v), Some(n)) => (v, n),
        _ => return Err(ExtractError::unsupported(&url)),
    };
    let a = query_param(&url, "a").unwrap_or_default();
    let base = origin(&url).ok_or_else(|| ExtractError::unsupported(&url))?;
    let (page_url, html, cookies) = http.get_with_cookies(&url, &[]).await?;
    let cookie = cookies.join("; ");
    let mut h: Vec<(&str, &str)> = vec![("Referer", page_url.as_str()), ("X-Requested-With", "XMLHttpRequest")];
    if !cookie.is_empty() {
        h.push(("Cookie", &cookie));
    }
    let body = http.post_form(&format!("{base}/P/Data/VideoJSON"), &[("video", &v), ("node", &node), ("a", &a)], &h).await?;
    let vj: Value = serde_json::from_str(&body).map_err(|_| ExtractError::login("YuJa: this video is only for signed-in users (pass --cookies)"))?;
    if vj["success"].as_bool() == Some(false) || vj["video"].is_null() {
        return Err(ExtractError::login("YuJa: this video is only for signed-in users (pass --cookies)"));
    }
    let video = &vj["video"];
    let link = jstr(video, &["videoLink"]).ok_or_else(|| ExtractError::unavailable("YuJa: the video has no source"))?;
    let token = jstr(&vj, &["contentToken"]).unwrap_or_default();
    let src_url = format!(
        "{base}/P/Data/VideoSource?video={}&videoPID={}&videoListNodePID={}&mp4Only=false&useCookie=false&includeThumbnails=false&contentToken={}",
        enc(&link),
        enc(&v),
        enc(&node),
        enc(&token)
    );
    let src = http.get_json(&src_url, &h).await?;
    let formats = stream_formats(&src);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("YuJa gave no stream for this video"));
    }
    let thumb = src["streams"][0]["thumbnailList"][0]["url"].as_str().map(str::to_string)
        .or_else(|| meta(&html, &["og:image"]));
    Ok(Extracted::Video(Media {
        id: v.clone(),
        title: jstr(video, &["title"]).or_else(|| meta(&html, &["og:title"])).or_else(|| crate::extract::util::html_title(&html).map(|t| t.trim().to_string()).filter(|t| !t.is_empty())).unwrap_or_else(|| v.clone()),
        extractor: "yuja".into(),
        webpage_url: url.clone(),
        description: jstr(video, &["description"]).filter(|d| !d.trim().is_empty()),
        duration: jnum(video, &["duration"]),
        thumbnail: thumb.clone(),
        thumbnails: thumb.map(|url| vec![Thumbnail { url, width: None, height: None }]).unwrap_or_default(),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links_and_sources() {
        assert!(matches("https://uwyo.video.yuja.com/V/Video?v=8043414&node=34306619&a=197325116"));
        assert!(matches("https://evergreen.yuja.com/V/Video?v=1&node=2"));
        assert!(!matches("https://www.yuja.com/video-platform/"));
        assert!(!matches("https://uwyo.video.yuja.com/V/Video?v=8043414"));
        let src = json!({"streams":[{"typeAndVideoSourceMap":{"HLS":{"fileURL":"https://my.yuja.com/P/Data/VideoUrl/a-index.m3u8?sig=1"}},"isScreenCapture":false,"hasAudioCodec":true},
            {"typeAndVideoSourceMap":{"HLS":{"fileURL":"https://my.yuja.com/P/Data/VideoUrl/b-index.m3u8?sig=2"}},"isScreenCapture":true,"hasAudioCodec":false}]});
        let f = stream_formats(&src);
        assert_eq!(f.len(), 2);
        assert_eq!((f[0].format_id.as_str(), f[0].format_note.as_deref()), ("hls", Some("camera")));
        assert_eq!((f[1].format_id.as_str(), f[1].acodec.as_deref(), f[1].preference), ("hls-1", Some("none"), Some(-10)));
    }
}
