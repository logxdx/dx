//! Aitube.kz videos (`aitube.kz/video?id=<uuid>`, `aitube.kz/embed/?id=<uuid>`): the page's Next.js `videoInfo`
//! names the video, the static-access API serves its HLS playlist, and the page's JSON-LD adds the upload time.

use super::common::{next_data, re};
use crate::extract::util::{date_from_unix, json_ld, jstr, ju64, meta, query_param, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use std::sync::OnceLock;

fn video_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    if !re(&RE, r"^https?://aitube\.kz/(?:video|embed/)\?(?:[^?]+)?id=[\w-]+").is_match(url) {
        return None;
    }
    query_param(url, "id").filter(|i| !i.is_empty() && i.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '-'))
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(url, &[]).await?;
    let info = next_data(&html).map(|d| d["props"]["pageProps"]["videoInfo"].clone()).filter(|v| v.is_object());
    let Some(info) = info else {
        return Err(ExtractError::unavailable("Aitube: the page has no video (removed, or the site has closed)"));
    };
    let ld = json_ld(&html).into_iter().find(|v| v["@type"] == "VideoObject").unwrap_or_default();
    let title = jstr(&info, &["title"])
        .filter(|t| !t.is_empty())
        .or_else(|| meta(&html, &["name", "og:title"]))
        .or_else(|| jstr(&ld, &["name"]))
        .unwrap_or_else(|| id.clone());
    let timestamp = jstr(&ld, &["uploadDate"]).and_then(|d| unix_from_iso(&d));
    let manifest = format!("https://api-http.aitube.kz/kz.aitudala.aitube.staticaccess/video/{id}/video");
    Ok(Extracted::Video(Media {
        title,
        extractor: "AitubeKZVideo".into(),
        webpage_url: url.to_string(),
        description: jstr(&info, &["description"]).or_else(|| jstr(&ld, &["description"])),
        view_count: ju64(&info, &["viewCount"]).or_else(|| meta(&html, &["ya:ovs:views_total"]).and_then(|v| v.parse().ok())),
        like_count: ju64(&info, &["likeCount"]),
        channel: jstr(&info, &["channelTitle"]),
        channel_id: jstr(&info, &["channelId"]),
        thumbnail: jstr(&info, &["coverUrl"]).or_else(|| jstr(&ld, &["thumbnailUrl"])),
        duration: jstr(&ld, &["duration"]).and_then(|d| crate::extract::util::parse_duration(&d)),
        timestamp,
        upload_date: timestamp.map(date_from_unix),
        formats: vec![Format::hls("hls", &manifest)],
        id,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        let id = "9291d29b-c038-49a1-ad42-3da2051d353c";
        assert_eq!(
            video_id("https://aitube.kz/video?id=9291d29b-c038-49a1-ad42-3da2051d353c&playlistId=d55b1f5f&season=1").as_deref(),
            Some(id)
        );
        assert_eq!(video_id("https://aitube.kz/embed/?id=9291d29b-c038-49a1-ad42-3da2051d353c").as_deref(), Some(id));
        assert_eq!(
            video_id("https://aitube.kz/video?season=1&id=9291d29b-c038-49a1-ad42-3da2051d353c&playlistId=x").as_deref(),
            Some(id)
        );
        assert!(!matches("https://aitube.kz/channel?id=1"));
    }
}
