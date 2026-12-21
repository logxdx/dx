//! 9GAG animated posts (`9gag.com/gag/<id>`) through the site's post API: the MP4/WebM renditions (H.264, VP8,
//! VP9, H.265 where present).

use crate::extract::util::{date_from_unix, host, html_unescape, jnum, jstr, ju64, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};
use serde_json::Value;

pub fn matches(url: &str) -> bool {
    post_id(url).is_some()
}

fn post_id(url: &str) -> Option<String> {
    if host(url) != "9gag.com" {
        return None;
    }
    match path_parts(url).as_slice() {
        [g, id, ..] if g == "gag" && id.chars().all(|c| c.is_ascii_alphanumeric()) => Some(id.clone()),
        _ => None,
    }
}

fn parse(images: &Value) -> (Vec<Format>, Vec<Thumbnail>, Option<f64>) {
    let (mut formats, mut thumbs, mut duration) = (Vec::new(), Vec::new(), None);
    for (key, img) in images.as_object().into_iter().flatten() {
        let Some(u) = jstr(img, &["url"]) else { continue };
        let ext = crate::extract::util::url_ext(&u).unwrap_or_default();
        let (w, h) = (ju64(img, &["width"]).map(|x| x as u32), ju64(img, &["height"]).map(|x| x as u32));
        let id = key.trim_start_matches("image").to_string();
        if ext == "jpg" || ext == "png" || ext == "webp" {
            thumbs.push(Thumbnail { url: u, width: w, height: h });
            continue;
        }
        if ext != "mp4" && ext != "webm" {
            continue;
        }
        duration = duration.or(jnum(img, &["duration"]));
        let silent = jnum(img, &["hasAudio"]) == Some(0.0);
        let mut push = |fid: String, url: String, vcodec: Option<&str>, ext: &str| {
            let mut f = Format::http(&fid, &url, ext);
            f.width = w;
            f.height = h;
            f.vcodec = vcodec.map(str::to_string);
            if silent {
                f.acodec = Some("none".into());
            }
            formats.push(f);
        };
        for vc in ["vp8", "vp9", "h265"] {
            if let Some(cu) = jstr(img, &[&format!("{vc}Url")]) {
                let cext = crate::extract::util::url_ext(&cu).unwrap_or_else(|| "mp4".into());
                push(format!("{id}-{vc}"), cu, Some(vc), &cext);
            }
        }
        push(id, u, None, &ext);
    }
    thumbs.sort_by_key(|t| t.width.unwrap_or(0));
    (formats, thumbs, duration)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = post_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let d = http.get_json(&format!("https://9gag.com/v1/post?id={id}"), &[("Accept", "application/json")]).await?;
    let post = d.pointer("/data/post").filter(|p| p.is_object()).ok_or_else(|| ExtractError::unavailable("9GAG: post not found"))?;
    let (formats, thumbnails, duration) = parse(&post["images"]);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("this 9GAG post has no video"));
    }
    let ts = jnum(post, &["creationTs"]).map(|t| t as i64);
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(post, &["title"]).map(|t| html_unescape(&t)).unwrap_or_else(|| id.clone()),
        extractor: "9gag".into(),
        webpage_url: format!("https://9gag.com/gag/{id}"),
        uploader: jstr(post, &["creator", "fullName"]),
        uploader_id: jstr(post, &["creator", "username"]),
        duration,
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        like_count: ju64(post, &["upVoteCount"]),
        age_limit: jnum(post, &["nsfw"]).map(|n| if n > 0.0 { 18 } else { 0 }),
        tags: post["tags"].as_array().map(|a| a.iter().filter_map(|t| jstr(t, &["key"])).collect()).unwrap_or_default(),
        thumbnail: thumbnails.last().map(|t| t.url.clone()),
        thumbnails,
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_images() {
        assert_eq!(post_id("https://9gag.com/gag/ajgp66G").as_deref(), Some("ajgp66G"));
        assert_eq!(post_id("https://9gag.com/tag/funny"), None);
        let imgs = serde_json::json!({"image460":{"width":460,"height":323,"url":"https://i/a_460s.jpg"},
            "image460sv":{"width":460,"height":322,"url":"https://i/a_460sv.mp4","hasAudio":1,"duration":26,"vp9Url":"https://i/a_460svvp9.webm"}});
        let (f, t, d) = parse(&imgs);
        assert_eq!(f.iter().map(|f| f.format_id.as_str()).collect::<Vec<_>>(), vec!["460sv-vp9", "460sv"]);
        assert_eq!(f[0].ext, "webm");
        assert_eq!((t.len(), d), (1, Some(26.0)));
    }
}
