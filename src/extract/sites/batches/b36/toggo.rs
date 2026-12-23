//! TOGGO, Super RTL's children's site (`toggo.de/[toggolino/]<show>/.../folge|video/<slug>`): the asset store names
//! the episode's Brightcove video (account 6057955896001), which dx's Brightcove extractor reads; the asset gives
//! title, series, season, episode and thumbnails. Streams that exist only with DRM answer DRM_PROTECTED; dx does not
//! rewrite DRM manifest links into hidden clear ones as yt-dlp does. Some episodes play only in Germany.

use super::common::re;
use crate::extract::sites::brightcove;
use crate::extract::util::{jnum, jstr, query_param};
use crate::extract::{ExtractError, Extracted, Http, Result, Thumbnail};
use std::sync::OnceLock;

const ACCOUNT: &str = "6057955896001";

fn slug(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    // yt-dlp: `toggo.de/(toggolino/)?<show>/(folge|video)/<id>`; the site now nests `serien/<series>/` in between.
    re(&RE, r"^https?://(?:www\.)?toggo\.de/(?:[^/?#]+/)+(?:folge|video)/([^/?#]+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    slug(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let display_id = slug(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let v = http.get_json(&format!("https://production-n.toggo.de/api/assetstore/vod/asset/{display_id}"), &[]).await?;
    let data = &v["data"];
    let bc_id = data["custom_fields"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|f| f["key"].as_str() == Some("video-cloud-id"))
        .and_then(|f| jstr(f, &["value"]))
        .ok_or_else(|| ExtractError::unavailable("TOGGO: episode not found"))?;
    let bc_url = format!("http://players.brightcove.net/{ACCOUNT}/default_default/index.html?videoId={bc_id}");
    let bc = brightcove::extract(http, &bc_url).await.map_err(|e| {
        if e.message.contains("not found") {
            // Since 2026 Brightcove answers ACCOUNT_NOT_FOUND: the site plays from RTL's own VOD CDN now.
            ExtractError::unavailable("TOGGO: the episode's Brightcove account no longer exists (the site moved to RTL's player, which dx doesn't read)")
        } else {
            e
        }
    })?;
    let Extracted::Video(mut m) = bc else {
        return Err(ExtractError::parse("TOGGO: unexpected Brightcove answer"));
    };
    if let Some(id) = jstr(data, &["id"]) {
        m.id = id;
    }
    if let Some(t) = jstr(data, &["title"]) {
        m.title = t;
    }
    m.description = jstr(data, &["description"]).or(m.description);
    m.extractor = "toggo".into();
    m.webpage_url = url.to_string();
    m.channel = jstr(data, &["series_title"]);
    m.playlist = jstr(data, &["season_title"]).or_else(|| jstr(data, &["series_title"]));
    m.playlist_id = jstr(data, &["season_id"]);
    m.playlist_index = jnum(data, &["episode_no"]).map(|n| n as usize);
    let thumbs: Vec<Thumbnail> = data["images"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(_, u)| u.as_str())
        .map(|u| Thumbnail { url: u.to_string(), width: query_param(u, "width").and_then(|w| w.parse().ok()), height: None })
        .collect();
    if !thumbs.is_empty() {
        m.thumbnail = thumbs.iter().max_by_key(|t| t.width.unwrap_or(0)).map(|t| t.url.clone());
        m.thumbnails = thumbs;
    }
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(slug("https://www.toggo.de/weihnachtsmann--co-kg/folge/ein-geschenk-fuer-zwei").as_deref(), Some("ein-geschenk-fuer-zwei"));
        assert_eq!(
            slug("https://www.toggo.de/grizzy--die-lemminge/folge/ab-durch-die-wand-vogelfrei-rock'n'lemming").as_deref(),
            Some("ab-durch-die-wand-vogelfrei-rock'n'lemming")
        );
        assert!(matches("https://www.toggo.de/toggolino/paw-patrol/video/paw-patrol-rettung-im-anflug"));
        assert_eq!(
            slug("https://www.toggo.de/toggolino/mister-maker/serien/mister-maker-vse123/folge/das-krimskrams-bild-vep2547").as_deref(),
            Some("das-krimskrams-bild-vep2547")
        );
        assert!(!matches("https://www.toggo.de/toggolino/paw-patrol"));
    }
}
