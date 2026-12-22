//! Aparat videos (`aparat.com/v/<hash>`, `/video/video/embed/videohash/<hash>`) through the site's video API: the
//! player's sources (`multiSRC`: MP4 per quality, HLS), else the HLS and download links, and the video's metadata.

use super::common::cap;
use crate::extract::util::{host, jstr, ju64, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn video_id(url: &str) -> Option<String> {
    if host(url) != "aparat.com" {
        return None;
    }
    cap(r"^https?://(?:www\.)?aparat\.com/(?:v/|video/video/embed/videohash/)([a-zA-Z0-9]+)", url, "")
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let api = format!("https://www.aparat.com/api/fa/v1/video/video/show/videohash/{id}?pr=1&mf=1");
    let v = http.get_json(&api, &[]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("Aparat: video not found or removed"),
        _ => e,
    })?;
    let a = &v["data"]["attributes"];
    if a.is_null() || jstr(a, &["deleted"]).as_deref() == Some("yes") {
        return Err(ExtractError::unavailable("Aparat: video not found or removed"));
    }
    if jstr(a, &["video_pass"]).is_some() {
        return Err(ExtractError::login("Aparat: this video is password-protected"));
    }
    let mut formats = Vec::new();
    for item in a["playerOption"]["multiSRC"].as_array().into_iter().flatten().flat_map(|s| s.as_array().into_iter().flatten()) {
        let Some(src) = jstr(item, &["src"]).filter(|s| s.starts_with("http")) else { continue };
        let ty = jstr(item, &["type"]).unwrap_or_default();
        if ty == "application/vnd.apple.mpegurl" || src.contains(".m3u8") {
            formats.push(Format::hls("hls", &src));
        } else {
            let label = jstr(item, &["label"]).filter(|l| l != "-");
            let ext = crate::extract::util::mime_ext(&ty).unwrap_or("mp4");
            let mut f = Format::http(&format!("http-{}", label.clone().unwrap_or_else(|| ext.to_string())), &src, ext);
            f.height = label.as_deref().and_then(|l| cap(r"(\d+)[pP]", l, "")).and_then(|h| h.parse().ok());
            formats.push(f);
        }
    }
    if formats.is_empty() {
        if let Some(h) = jstr(a, &["hls_link"]) {
            formats.push(Format::hls("hls", &h));
        }
        for (i, l) in a["file_link_all"].as_array().into_iter().flatten().enumerate() {
            if let Some(u) = jstr(l, &["urls", "0"]) {
                let id = jstr(l, &["profile"]).map(|p| format!("http-{p}")).unwrap_or_else(|| format!("http-{i}"));
                let mut f = Format::http(&id, &u, "mp4");
                f.height = jstr(l, &["profile"]).and_then(|p| cap(r"(\d+)[pP]", &p, "")).and_then(|h| h.parse().ok());
                formats.push(f);
            }
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Aparat gave no video link"));
    }
    let ts = jstr(a, &["mdate"]).and_then(|t| unix_from_iso(&t));
    let tags = a["tags"]
        .as_array()
        .map(|t| t.iter().filter_map(|x| x.as_str()).map(str::trim).filter(|x| !x.is_empty()).map(str::to_string).collect())
        .unwrap_or_default();
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(a, &["title"]).unwrap_or_else(|| id.clone()),
        extractor: "aparat".into(),
        webpage_url: format!("https://www.aparat.com/v/{id}"),
        description: jstr(a, &["description"]),
        uploader: jstr(a, &["sender_name"]).or_else(|| jstr(a, &["owner_username"])),
        uploader_id: jstr(a, &["owner_username"]),
        duration: jstr(a, &["duration"]).and_then(|d| d.parse().ok()),
        timestamp: ts,
        upload_date: ts.map(crate::extract::util::date_from_unix),
        view_count: ju64(a, &["visit_cnt_non_formatted"]),
        like_count: ju64(a, &["like_cnt_non_formatted"]),
        thumbnail: jstr(a, &["big_poster"]).or_else(|| jstr(a, &["playerOption", "poster"])),
        tags,
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn ids() {
        assert_eq!(super::video_id("http://www.aparat.com/v/wP8On").as_deref(), Some("wP8On"));
        assert_eq!(super::video_id("https://www.aparat.com/v/8dflw/").as_deref(), Some("8dflw"));
        assert_eq!(super::video_id("http://www.aparat.com/video/video/embed/videohash/wP8On/vt/frame").as_deref(), Some("wP8On"));
        assert_eq!(super::video_id("https://www.aparat.com/thezoomit"), None);
    }
}
