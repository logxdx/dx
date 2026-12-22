//! Substack video and podcast posts (`<name>.substack.com/p/<slug>`) through the publication's posts API: a video
//! upload has an MP4 and an HLS rendition at `/api/v1/video/upload/<id>/src`, a podcast its audio file. A post for paid
//! subscribers only answers without them.

use crate::extract::util::{date_from_unix, host, jnum, jstr, path_parts, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

pub fn matches(url: &str) -> bool {
    post_ref(url).is_some()
}

/// (publication origin, slug).
fn post_ref(url: &str) -> Option<(String, String)> {
    let h = host(url);
    if !h.ends_with(".substack.com") || h == "www.substack.com" || h == "api.substack.com" {
        return None;
    }
    match path_parts(url).as_slice() {
        [p, slug, ..] if p == "p" && !slug.is_empty() => Some((format!("https://{h}"), slug.clone())),
        _ => None,
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (origin, slug) = post_ref(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let d = http.get_json(&format!("{origin}/api/v1/posts/{slug}"), &[]).await?;
    let id = d["id"].as_u64().map(|n| n.to_string()).unwrap_or_else(|| slug.clone());
    let mut formats = Vec::new();
    let duration;
    match d["type"].as_str() {
        Some("video") => {
            let v = &d["videoUpload"];
            let vid = jstr(v, &["id"]).ok_or_else(|| ExtractError::login("this Substack video is for paid subscribers"))?;
            let mut mp4 = Format::http("mp4", &format!("{origin}/api/v1/video/upload/{vid}/src?type=mp4"), "mp4");
            mp4.width = jnum(v, &["width"]).map(|x| x as u32);
            mp4.height = jnum(v, &["height"]).map(|x| x as u32);
            mp4.preference = Some(1);
            formats.push(mp4);
            formats.push(Format::hls("hls", &format!("{origin}/api/v1/video/upload/{vid}/src?type=hls")));
            duration = jnum(v, &["duration"]);
        }
        Some("podcast") => {
            let u = jstr(&d, &["podcast_url"]).ok_or_else(|| ExtractError::login("this Substack episode is for paid subscribers"))?;
            let ext = crate::extract::util::url_ext(&u).filter(|e| matches!(e.as_str(), "mp3" | "m4a" | "aac" | "ogg" | "opus")).unwrap_or_else(|| "mp3".into());
            formats.push(Format::http("audio", &u, &ext).audio_only(&ext));
            duration = jnum(&d, &["podcast_duration"]);
        }
        Some(t) => return Err(ExtractError::unavailable(format!("this Substack post is a {t} post, with no video or audio"))),
        None => return Err(ExtractError::parse("Substack: no post data")),
    }
    let ts = jstr(&d, &["post_date"]).and_then(|t| unix_from_iso(&t));
    Ok(Extracted::Video(Media {
        id,
        title: jstr(&d, &["title"]).unwrap_or_else(|| slug.clone()),
        extractor: "substack".into(),
        webpage_url: jstr(&d, &["canonical_url"]).unwrap_or_else(|| url.to_string()),
        description: jstr(&d, &["description"]).or_else(|| jstr(&d, &["subtitle"])),
        uploader: jstr(&d, &["publishedBylines", "0", "name"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration,
        like_count: d["reactions"]["❤"].as_u64(),
        thumbnail: jstr(&d, &["cover_image"]),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn links() {
        assert_eq!(
            super::post_ref("https://haleynahman.substack.com/p/i-made-a-vlog?s=r"),
            Some(("https://haleynahman.substack.com".into(), "i-made-a-vlog".into()))
        );
        assert_eq!(super::post_ref("https://haleynahman.substack.com/archive"), None);
        assert_eq!(super::post_ref("https://substack.com/p/x"), None);
    }
}
