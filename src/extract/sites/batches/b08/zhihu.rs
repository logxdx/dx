//! Zhihu videos (`zhihu.com/zvideo/<id>`) through its v4 API: one MP4 per quality and the video's metadata.

use super::common::cap;
use crate::extract::util::{date_from_unix, jnum, jstr, ju64};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn video_id(url: &str) -> Option<String> {
    cap(r"^https?://(?:www\.)?zhihu\.com/zvideo/([0-9]+)", url, "")
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let z = http.get_json(&format!("https://www.zhihu.com/api/v4/zvideos/{id}"), &[]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("Zhihu: video not found or removed"),
        _ => e,
    })?;
    let video = &z["video"];
    let mut formats = Vec::new();
    if let Some(list) = video["playlist"].as_object() {
        for (fid, q) in list {
            let Some(u) = jstr(q, &["url"]).or_else(|| jstr(q, &["play_url"])) else { continue };
            let mut f = Format::http(fid, &u, crate::extract::util::url_ext(&u).as_deref().unwrap_or("mp4"));
            f.asr = ju64(q, &["sample_rate"]).map(|n| n as u32);
            f.filesize = ju64(q, &["size"]);
            f.fps = jnum(q, &["fps"]);
            f.width = ju64(q, &["width"]).map(|n| n as u32);
            f.height = ju64(q, &["height"]).map(|n| n as u32);
            f.tbr = jnum(q, &["bitrate"]);
            formats.push(f);
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Zhihu gave no video link"));
    }
    let ts = jnum(&z, &["published_at"]).map(|t| t as i64);
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(&z, &["title"]).unwrap_or_else(|| id.clone()),
        extractor: "zhihu".into(),
        webpage_url: format!("https://www.zhihu.com/zvideo/{id}"),
        description: jstr(&z, &["description"]),
        uploader: jstr(&z, &["author", "name"]),
        uploader_id: jstr(&z, &["author", "id"]),
        duration: jnum(video, &["duration"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        view_count: ju64(&z, &["play_count"]),
        like_count: ju64(&z, &["liked_count"]),
        thumbnail: jstr(video, &["thumbnail"]).or_else(|| jstr(&z, &["image_url"])),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn ids() {
        assert_eq!(super::video_id("https://www.zhihu.com/zvideo/1342930761977176064").as_deref(), Some("1342930761977176064"));
        assert_eq!(super::video_id("https://www.zhihu.com/question/1"), None);
    }
}
