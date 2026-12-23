//! Télé-Québec: Zone vidéo and Coucou media (`zonevideo.telequebec.tv/media/<id>`, `coucou.telequebec.tv/videos/<id>`),
//! Squat (`squat.telequebec.tv/videos/<id>`), show pages (`<show>.telequebec.tv/emissions/...`, `telequebec.tv/...`
//! naming a `mediaId`), the live channel (`zonevideo.telequebec.tv/endirect`) and the newer player
//! (`video.telequebec.tv/player[-live]/<id>`). Every video is a Brightcove video, played by dx's Brightcove
//! extractor with Télé-Québec's metadata laid over it. Brightcove answers a geo block outside Canada.

use super::common::{re, search};
use crate::extract::util::{date_from_unix, jstr, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Http, Media, Result};
use serde_json::Value;
use std::sync::OnceLock;

const ACCOUNT: &str = "6150020952001";

#[derive(Debug, PartialEq)]
enum Kind {
    Media(String),
    Squat(String),
    Live,
    Video(String),
    Emission,
}

fn kind(url: &str) -> Option<Kind> {
    static MEDIA: OnceLock<regex::Regex> = OnceLock::new();
    static SQUAT: OnceLock<regex::Regex> = OnceLock::new();
    static LIVE: OnceLock<regex::Regex> = OnceLock::new();
    static VIDEO: OnceLock<regex::Regex> = OnceLock::new();
    static EMISSION: OnceLock<regex::Regex> = OnceLock::new();
    if let Some(c) = re(&MEDIA, r"^https?://(?:zonevideo\.telequebec\.tv/media|coucou\.telequebec\.tv/videos)/(\d+)").captures(url) {
        return Some(Kind::Media(c[1].to_string()));
    }
    if let Some(c) = re(&SQUAT, r"^https?://squat\.telequebec\.tv/videos/(\d+)").captures(url) {
        return Some(Kind::Squat(c[1].to_string()));
    }
    if re(&LIVE, r"^https?://zonevideo\.telequebec\.tv/endirect").is_match(url) {
        return Some(Kind::Live);
    }
    if let Some(c) = re(&VIDEO, r"^https?://video\.telequebec\.tv/player(?:-live)?/(\d+)").captures(url) {
        return Some(Kind::Video(c[1].to_string()));
    }
    // Show pages: yt-dlp takes any `telequebec.tv` path; the bare home page is left alone.
    if re(&EMISSION, r"^https?://(?:[^/]+\.telequebec\.tv/emissions/|(?:www\.)?telequebec\.tv/)[^?#&]+").is_match(url) {
        return Some(Kind::Emission);
    }
    None
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn brightcove_url(video: &str, player: &str, account: &str) -> String {
    format!("https://players.brightcove.net/{account}/{player}_default/index.html?videoId={video}")
}

/// The Brightcove video with `meta`'s fields laid over it.
async fn brightcove(http: &Http, url: &str, video: &str, player: &str, account: &str, meta: Media) -> Result<Extracted> {
    let mut m = match crate::extract::sites::brightcove::extract(http, &brightcove_url(video, player, account)).await? {
        Extracted::Video(m) => m,
        other => return Ok(other),
    };
    m.webpage_url = url.into();
    m.extractor = meta.extractor;
    if !meta.title.is_empty() {
        m.title = meta.title;
    }
    m.description = meta.description.or(m.description);
    m.channel = meta.channel.or(m.channel);
    m.timestamp = meta.timestamp.or(m.timestamp);
    m.upload_date = meta.upload_date.or(m.upload_date);
    m.duration = meta.duration.or(m.duration);
    Ok(Extracted::Video(m))
}

async fn media(http: &Http, url: &str, id: &str, mut meta: Media) -> Result<Extracted> {
    let d = http.get_json(&format!("https://mnmedias.api.telequebec.tv/api/v3/media/{id}"), &[]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("Télé-Québec: no such media"),
        _ => e,
    })?;
    let m = &d["media"];
    let source = m["streamInfos"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|s| s["source"] == "Brightcove")
        .and_then(|s| jstr(s, &["sourceId"]))
        .ok_or_else(|| ExtractError::unavailable("Télé-Québec: no Brightcove stream for this media"))?;
    meta.extractor = "TeleQuebec".into();
    meta.description = meta.description.or_else(|| m["descriptions"].as_array().and_then(|a| a.last()).and_then(|x| jstr(x, &["text"])));
    meta.channel = meta.channel.or_else(|| jstr(&m["product"]["season"], &["serie", "titre"]));
    brightcove(http, url, &source, "22gPKdt7f", ACCOUNT, meta).await
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Media(id) => media(http, url, &id, Media::default()).await,
        Kind::Squat(id) => {
            let v = http.get_json(&format!("https://squat.api.telequebec.tv/v1/videos/{id}"), &[]).await?;
            let media_id = jstr(&v, &["sourceId"]).ok_or_else(|| ExtractError::unavailable("Télé-Québec Squat: no media for this video"))?;
            let ts = jstr(&v, &["datePublication"]).and_then(|t| unix_from_iso(&t));
            let meta = Media {
                title: jstr(&v, &["titre"]).unwrap_or_default(),
                description: jstr(&v, &["description"]),
                channel: jstr(&v, &["container"]),
                timestamp: ts,
                upload_date: ts.map(date_from_unix),
                ..Default::default()
            };
            media(http, url, &media_id, meta).await
        }
        Kind::Live => {
            let meta = Media { extractor: "TeleQuebecLive".into(), ..Default::default() };
            let mut r = brightcove(http, url, "6159095684001", "skCsmi2Uw", ACCOUNT, meta).await?;
            if let Extracted::Video(m) = &mut r {
                m.is_live = Some(true);
            }
            Ok(r)
        }
        Kind::Video(id) => {
            let api = |path: String| async move {
                let d = http.get_json(&format!("https://beacon.playback.api.brightcove.com/telequebec/api/assets/{path}?device_layout=web&device_type=web"), &[]).await?;
                Ok::<Value, ExtractError>(d["data"].clone())
            };
            let asset = api(id.clone()).await?["asset"].clone();
            let stream_id = jstr(&asset, &["streams", "0", "id"]).ok_or_else(|| ExtractError::unavailable("Télé-Québec: no stream for this video"))?;
            let stream = api(format!("{id}/streams/{stream_id}")).await?["stream"].clone();
            let video = jstr(&stream, &["url"]).ok_or_else(|| ExtractError::unavailable("Télé-Québec: no stream for this video"))?;
            let account = jstr(&stream, &["video_provider_details", "account_id"]).unwrap_or_else(|| "6101674910001".into());
            let meta = Media {
                extractor: "TeleQuebecVideo".into(),
                description: jstr(&asset, &["long_description"]).or_else(|| jstr(&asset, &["short_description"])),
                channel: jstr(&asset, &["series_original_name"]),
                ..Default::default()
            };
            brightcove(http, url, &video, "default", &account, meta).await
        }
        Kind::Emission => {
            let (_, page) = http.get_text(url, &[]).await?;
            let id = search(&page, &[r"mediaId\s*:\s*(\d+)"]).ok_or_else(|| ExtractError::unavailable("Télé-Québec: no video on this page"))?;
            Ok(Extracted::Url { url: format!("https://zonevideo.telequebec.tv/media/{id}") })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(kind("http://zonevideo.telequebec.tv/media/37578/un-petit-choc-et-puis-repart/un-chef-a-la-cabane"), Some(Kind::Media("37578".into())));
        assert_eq!(kind("https://coucou.telequebec.tv/videos/41788/idee-de-genie/l-heure-du-bain"), Some(Kind::Media("41788".into())));
        assert_eq!(kind("https://squat.telequebec.tv/videos/9314"), Some(Kind::Squat("9314".into())));
        assert_eq!(kind("http://zonevideo.telequebec.tv/endirect/"), Some(Kind::Live));
        assert_eq!(kind("https://video.telequebec.tv/player-live/28527"), Some(Kind::Video("28527".into())));
        assert_eq!(kind("http://bancpublic.telequebec.tv/emissions/emission-49/31986/jeunes-meres-sous-pression"), Some(Kind::Emission));
        assert_eq!(kind("http://www.telequebec.tv/documentaire/bebes-sur-mesure/"), Some(Kind::Emission));
        assert_eq!(kind("https://telequebec.tv/"), None);
        assert!(crate::extract::sites::brightcove::matches(&brightcove_url("6155972771001", "22gPKdt7f", ACCOUNT)));
    }
}
