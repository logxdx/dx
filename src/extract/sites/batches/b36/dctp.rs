//! dctp.tv films (`dctp.tv/filme/<slug>`): the site's static REST export on S3 (its current version named by
//! `version.json`) maps the slug to a medium, whose UUID names the M4V files: an HLS rendition on
//! `cdn-segments.dctp.tv` and the same file on S3 and on `cdn-media.dctp.tv`, in 4:3 or 16:9 (plus 720p when wide).

use super::common::re;
use crate::extract::util::{date_from_unix, jnum, jstr, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};
use serde_json::Value;
use std::sync::OnceLock;

const BASE: &str = "http://dctp-ivms2-restapi.s3.amazonaws.com";

fn slug(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?dctp\.tv/(?:#/)?filme/([^/?#&]+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    slug(url).is_some()
}

fn formats(uuid: &str, is_wide: bool) -> Vec<Format> {
    let mut out = Vec::new();
    let mut add = |suffix: &str, height: Option<u32>| {
        let file = |host: &str| format!("https://{host}/{uuid}_dctp_{suffix}.m4v");
        out.push(Format::hls(&format!("hls-{suffix}"), &format!("{}/playlist.m3u8", file("cdn-segments.dctp.tv"))));
        for (id, host) in [("s3", "completed-media.s3.amazonaws.com"), ("http", "cdn-media.dctp.tv")] {
            let mut f = Format::http(&format!("{id}-{suffix}"), &file(host), "m4v");
            f.height = height;
            out.push(f);
        }
    };
    add(&format!("0500_{}", if is_wide { "16x9" } else { "4x3" }), None);
    if is_wide {
        add("720p", Some(720));
    }
    out
}

fn media(m: &Value, display_id: &str, url: &str) -> Result<Media> {
    let uuid = jstr(m, &["uuid"]).ok_or_else(|| ExtractError::unavailable("dctp.tv: this film has no media"))?;
    let ts = jstr(m, &["created"]).and_then(|c| unix_from_iso(&c));
    let thumbnails: Vec<Thumbnail> = m["images"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| {
            Some(Thumbnail {
                url: jstr(i, &["url"]).filter(|u| u.starts_with("http"))?,
                width: jnum(i, &["width"]).map(|w| w as u32),
                height: jnum(i, &["height"]).map(|h| h as u32),
            })
        })
        .collect();
    Ok(Media {
        title: jstr(m, &["title"]).unwrap_or_else(|| display_id.to_string()),
        id: uuid.clone(),
        extractor: "DctpTv".into(),
        webpage_url: url.to_string(),
        description: jstr(m, &["description"]).or_else(|| jstr(m, &["teaser"])),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jnum(m, &["duration_in_ms"]).map(|d| d / 1000.0),
        thumbnail: thumbnails.first().map(|t| t.url.clone()),
        thumbnails,
        formats: formats(&uuid, m["is_wide"].as_bool().unwrap_or(false)),
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let display_id = slug(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let version = http.get_json(&format!("{BASE}/version.json"), &[]).await?;
    let v = jstr(&version, &["version_name"]).ok_or_else(|| ExtractError::parse("dctp.tv: no API version"))?;
    let api = format!("{BASE}/{v}/restapi");
    let info = http.get_json(&format!("{api}/slugs/{display_id}.json"), &[]).await.map_err(|e| {
        if e.code == "NOT_FOUND" || e.code == "HTTP_FORBIDDEN" {
            ExtractError::unavailable("dctp.tv: film not found")
        } else {
            e
        }
    })?;
    let object = jnum(&info, &["object_id"]).ok_or_else(|| ExtractError::unavailable("dctp.tv: film not found"))? as u64;
    let m = http.get_json(&format!("{api}/media/{object}.json"), &[]).await?;
    Ok(Extracted::Video(media(&m, &display_id, url)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_formats() {
        assert_eq!(
            slug("http://www.dctp.tv/filme/videoinstallation-fuer-eine-kaufhausfassade/").as_deref(),
            Some("videoinstallation-fuer-eine-kaufhausfassade")
        );
        assert_eq!(slug("https://www.dctp.tv/#/filme/sind-youtuber-die-besseren-lehrer").as_deref(), Some("sind-youtuber-die-besseren-lehrer"));
        assert!(!matches("https://www.dctp.tv/"));
        let f = formats("95ea", false);
        assert_eq!(f.len(), 3);
        assert_eq!(f[0].url, "https://cdn-segments.dctp.tv/95ea_dctp_0500_4x3.m4v/playlist.m3u8");
        assert_eq!(f[2].url, "https://cdn-media.dctp.tv/95ea_dctp_0500_4x3.m4v");
        assert_eq!(formats("95ea", true).len(), 6);
        let m = media(&serde_json::json!({"uuid":"95ea","title":"T","teaser":"Kurzfilm","duration_in_ms":71240,"is_wide":false}), "s", "u").unwrap();
        assert_eq!((m.duration, m.description.as_deref()), (Some(71.24), Some("Kurzfilm")));
    }
}
