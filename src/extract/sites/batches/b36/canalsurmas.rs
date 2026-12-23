//! Canal Sur Más (`canalsurmas.es/videos/<id>-<slug>`), RTVA's streaming site on the Interactvty platform. The site's
//! own server hands every visitor an anonymous JWT (`/api/fetch-api/jwt/token` with the client name, no user), which
//! the content API (`api-rtva.interactvty.com`) takes for a video's metadata and its media links (MP4 and HLS).
//! (yt-dlp logs in with a demo account instead; dx asks the site for the visitor token its web app uses.)

use super::common::re;
use crate::extract::util::{date_from_unix, jnum, jstr, unix_from_iso, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::{json, Value};
use std::sync::OnceLock;

const API: &str = "https://api-rtva.interactvty.com";

fn video_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?canalsurmas\.es/videos/(\d+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn formats(resources: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    for r in resources["results"].as_array().into_iter().flatten() {
        let Some(u) = jstr(r, &["media_url"]).filter(|u| u.starts_with("http")) else { continue };
        if out.iter().any(|f: &Format| f.url == u) {
            continue;
        }
        match url_ext(&u).as_deref() {
            Some("m3u8") => out.push(Format::hls("hls", &u)),
            ext => {
                let ext = ext.unwrap_or("mp4");
                let mut f = Format::http(&format!("http-{}", out.len()), &u, ext);
                f.height = super::common::search(&u, &[r"_(\d{3,4})p\.\w+$"]).and_then(|h| h.parse().ok());
                if let Some(h) = f.height {
                    f.format_id = format!("http-{h}p");
                }
                out.push(f);
            }
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let tok = http
        .post_json(
            "https://www.canalsurmas.es/api/fetch-api/jwt/token",
            &json!({"username": null, "password": null, "client": "canalsur"}),
            &[("Origin", "https://www.canalsurmas.es"), ("Referer", url)],
        )
        .await?;
    let access = jstr(&tok, &["access"]).ok_or_else(|| ExtractError::parse("Canal Sur Más: no visitor token"))?;
    let auth = format!("jwtok {access}");
    let hdr = [("Authorization", auth.as_str())];
    let info = http
        .get_json(&format!("{API}/api/2.0/contents/content/{id}/?optional_fields=description,image,duration,created_at,tags"), &hdr)
        .await?;
    let res = http.get_json(&format!("{API}/api/2.0/contents/content_resources/{id}/?optional_fields=media_url"), &hdr).await?;
    let formats = formats(&res);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Canal Sur Más: this video has no media"));
    }
    let ts = jstr(&info, &["created_at"]).and_then(|d| unix_from_iso(&d));
    Ok(Extracted::Video(Media {
        title: jstr(&info, &["name"]).map(|t| t.trim().to_string()).unwrap_or_else(|| id.clone()),
        id,
        extractor: "Canalsurmas".into(),
        webpage_url: url.to_string(),
        description: jstr(&info, &["description"]),
        thumbnail: jstr(&info, &["image"]),
        duration: jnum(&info, &["duration"]).filter(|d| *d > 0.0),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        tags: info["tags"].as_array().map(|a| a.iter().filter_map(|t| t.as_str().map(str::to_string)).collect()).unwrap_or_default(),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_resources() {
        assert_eq!(video_id("https://www.canalsurmas.es/videos/44006-el-gran-queo-1-lora-del-rio-sevilla-20072014").as_deref(), Some("44006"));
        assert!(!matches("https://www.canalsurmas.es/series/1"));
        let r = json!({"results":[{"media_url":"https://cdn.rtva.interactvty.com/a/0000051496_1080p.mp4"},{"media_url":"https://cdn.rtva.interactvty.com/a/0000051496_3R.m3u8"}]});
        let f = formats(&r);
        assert_eq!((f[0].format_id.as_str(), f[0].height), ("http-1080p", Some(1080)));
        assert_eq!(f[1].protocol, crate::extract::Protocol::M3u8);
    }
}
