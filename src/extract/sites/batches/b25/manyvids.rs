//! ManyVids (`manyvids.com/Video/<id>/<slug>`) through the store's `bff` API: the full file when the viewer may watch
//! it (bought, free, or a subscription; pass --cookies), else the public teaser, marked "(Preview)" as yt-dlp does.

use super::common::{clean_html, media, search};
use crate::extract::util::{date_from_unix, jpath, jstr, ju64, parse_duration, unix_from_iso, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Result};
use serde_json::Value;

const API: &str = "https://www.manyvids.com/bff/store/video";

fn video_id(url: &str) -> Option<String> {
    search(url, &[r"(?i)^https?://(?:www\.)?manyvids\.com/video/(\d+)"])
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// The formats of the `private` answer, and whether only the teaser is there.
fn formats(data: &Value) -> (Vec<Format>, bool) {
    let mut out = Vec::new();
    let mut preview_only = true;
    for (fid, path) in [("preview", &["teaser", "filepath"][..]), ("transcoded", &["transcodedFilepath"][..]), ("filepath", &["filepath"][..])] {
        let Some(u) = jpath(data, path).and_then(Value::as_str).filter(|u| u.starts_with("http")) else { continue };
        if url_ext(u).as_deref() == Some("m3u8") {
            out.push(Format::hls(&format!("{fid}-hls"), u));
        } else {
            let mut f = Format::http(fid, u, "mp4");
            f.height = search(u, &[r"_(\d{2,3}[02468])_"]).and_then(|h| h.parse().ok());
            f.preference = Some(match fid {
                "preview" => -10,
                "filepath" => 10,
                _ => 0,
            });
            out.push(f);
        }
        if fid != "preview" {
            preview_only = false;
        }
    }
    (out, preview_only)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (status, private) = http.get_json_status(&format!("{API}/{id}/private"), &[("Accept", "application/json")]).await?;
    if status == 410 || status == 404 {
        return Err(ExtractError::unavailable(format!(
            "ManyVids: {}",
            jstr(&private, &["statusMessage"]).unwrap_or_else(|| "no such video".into())
        )));
    }
    let (fmts, preview_only) = formats(&private["data"]);
    if fmts.is_empty() {
        return Err(ExtractError::login("ManyVids: no playable file for this video; it may need a purchase (pass --cookies)"));
    }
    let meta = http.get_json(&format!("{API}/{id}"), &[("Accept", "application/json")]).await.unwrap_or(Value::Null);
    let d = &meta["data"];
    let mut title = jstr(d, &["title"]).map(|t| clean_html(&t)).unwrap_or_else(|| id.clone());
    let mut vid = id.clone();
    if preview_only {
        title.push_str(" (Preview)");
        vid.push_str("-preview");
        tracing::warn!("ManyVids: only the preview is available; the video may be paid or subscription only (pass --cookies)");
    }
    let mut m = media("ManyVids", &vid, &title, &format!("https://www.manyvids.com/Video/{id}/"));
    m.description = jstr(d, &["description"]).map(|s| clean_html(&s));
    m.uploader = jstr(d, &["model", "displayName"]).map(|s| clean_html(&s));
    m.thumbnail = jstr(d, &["screenshot"]).or_else(|| jstr(d, &["thumbnail"])).filter(|u| u.starts_with("http"));
    m.view_count = ju64(d, &["viewsRaw"]).or_else(|| ju64(d, &["views"]));
    m.like_count = ju64(d, &["likesRaw"]).or_else(|| ju64(d, &["likes"]));
    m.timestamp = jstr(d, &["launchDate"]).and_then(|s| unix_from_iso(&s));
    m.upload_date = m.timestamp.map(date_from_unix);
    m.duration = jstr(d, &["videoDuration"]).and_then(|s| parse_duration(&s));
    m.tags = d["tagList"].as_array().into_iter().flatten().filter_map(|t| jstr(t, &["label"])).collect();
    m.age_limit = Some(18);
    m.formats = fmts;
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls_and_formats() {
        assert_eq!(video_id("https://www.manyvids.com/Video/530341/mv-tips-tricks").as_deref(), Some("530341"));
        assert_eq!(video_id("https://manyvids.com/video/935718/MY-FACE-REVEAL/").as_deref(), Some("935718"));
        assert!(video_id("https://www.manyvids.com/Profile/1/x/").is_none());
        let (f, p) = formats(&json!({"teaser": {"filepath": "https://ods.manyvids.com/1/x/preview/a_1693173165781.mp4_720.mp4"}}));
        assert!(p);
        assert_eq!((f.len(), f[0].format_id.as_str(), f[0].preference), (1, "preview", Some(-10)));
        let (f, p) = formats(&json!({"teaser": {"filepath": "https://a/x_360_.mp4"}, "filepath": "https://a/full_1080_x.mp4", "transcodedFilepath": "https://a/t.m3u8"}));
        assert!(!p);
        assert_eq!(f.len(), 3);
        assert_eq!(f[0].height, Some(360));
        assert_eq!(f[1].format_id, "transcoded-hls");
        assert_eq!(f[2].height, Some(1080));
    }
}
