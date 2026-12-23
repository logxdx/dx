//! Rooster Teeth (yt-dlp's RoosterTeeth, RoosterTeethSeries), on `svod-be.roosterteeth.com`:
//! - an episode or bonus feature (`[<sub>.]roosterteeth.com/episode|bonus-feature|watch/<slug>`): the watch API's
//!   video document names the HLS stream (the `web` client type gives the ad-free one); when that link answers 403
//!   for a Brightcove-encoded video, dx's Brightcove extractor reads the same video instead. FIRST-member videos
//!   answer LOGIN_REQUIRED without a member's `--cookies`;
//! - a series (`roosterteeth.com/series/<slug>[?season=<n>]`): its seasons' episodes, then its bonus features.
//! (Rooster Teeth closed in 2024; its API host no longer answers from everywhere.)

use super::common::re;
use crate::extract::util::{jnum, jstr, query_param, url_join};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Thumbnail};
use serde_json::Value;
use std::sync::OnceLock;

const API_BASE: &str = "https://svod-be.roosterteeth.com";
const BC_ACCOUNT: &str = "6203312018001";

enum Page {
    Episode(String),
    Series(String, Option<u32>),
}

fn page(url: &str) -> Option<Page> {
    static EP: OnceLock<regex::Regex> = OnceLock::new();
    static SERIES: OnceLock<regex::Regex> = OnceLock::new();
    if let Some(c) = re(&EP, r"^https?://(?:[^/?#]+?\.)?roosterteeth\.com/(?:bonus-feature|episode|watch)/([^/?#&]+)").captures(url) {
        return Some(Page::Episode(c[1].to_string()));
    }
    let c = re(&SERIES, r"^https?://(?:[^/?#]+?\.)?roosterteeth\.com/series/([^/?#&]+)").captures(url)?;
    Some(Page::Series(c[1].to_string(), query_param(url, "season").and_then(|s| s.parse().ok())))
}

pub fn matches(url: &str) -> bool {
    page(url).is_some()
}

/// The fields of an episode document (yt-dlp's `_extract_video_info`).
fn video_info(data: &Value) -> Media {
    let a = &data["attributes"];
    let title = jstr(a, &["title"]).or_else(|| jstr(a, &["display_title"])).unwrap_or_default();
    let episode_id = jstr(data, &["uuid"]);
    let mut id = jstr(data, &["id"]);
    if let Some(i) = id.as_mut() {
        // Bonus features share ids with episodes.
        if a.get("parent_content_id").is_some() {
            i.push_str("-bonus");
        }
    }
    let mut thumbnails = Vec::new();
    for img in data["included"]["images"].as_array().into_iter().flatten() {
        if !matches!(img["type"].as_str(), Some("episode_image" | "bonus_feature_image")) {
            continue;
        }
        for u in img["attributes"].as_object().into_iter().flatten().filter_map(|(_, u)| u.as_str()).filter(|u| u.starts_with("http")) {
            thumbnails.push(Thumbnail { url: u.to_string(), width: None, height: None });
        }
    }
    let ts = jstr(a, &["original_air_date"]).and_then(|d| crate::extract::util::unix_from_iso(&d));
    Media {
        id: id.or(episode_id).unwrap_or_default(),
        title,
        extractor: "RoosterTeeth".into(),
        description: jstr(a, &["description"]).or_else(|| jstr(a, &["caption"])),
        channel: jstr(a, &["show_title"]).or_else(|| jstr(a, &["parent_content_title"])),
        channel_id: jstr(a, &["channel_id"]),
        duration: jnum(a, &["length"]),
        timestamp: ts,
        upload_date: ts.map(crate::extract::util::date_from_unix),
        playlist_index: jnum(a, &["number"]).map(|n| n as usize),
        thumbnail: thumbnails.first().map(|t| t.url.clone()),
        thumbnails,
        tags: a["genres"].as_array().map(|g| g.iter().filter_map(|t| t.as_str().map(str::to_string)).collect()).unwrap_or_default(),
        ..Default::default()
    }
}

async fn episode(http: &Http, url: &str, slug: &str) -> Result<Media> {
    let api = format!("{API_BASE}/api/v1/watch/{slug}");
    let (status, v) = http.get_json_status(&format!("{api}/videos"), &[("Client-Type", "web")]).await?;
    if status == 403 && v["access"].as_bool() == Some(false) {
        return Err(ExtractError::login(format!("Rooster Teeth: {slug} is only available for FIRST members; pass --cookies")));
    }
    if status >= 400 {
        return Err(ExtractError::new("HTTP_STATUS", format!("Rooster Teeth: the video API answered {status}")));
    }
    let vd = &v["data"][0];
    let m3u8 = jstr(vd, &["attributes", "url"]).ok_or_else(|| ExtractError::unavailable("Rooster Teeth: no stream"))?;
    let is_bc = jstr(vd, &["attributes", "encoding_pipeline"]).as_deref() == Some("brightcove");
    let bc_id = jstr(vd, &["attributes", "uid"]);
    let mut formats = vec![Format::hls("hls", &m3u8)];
    let mut subtitles = Default::default();
    if is_bc && bc_id.is_some() {
        let direct = http.client().get(&m3u8).send().await.map(|r| r.status().as_u16()).unwrap_or(0);
        if direct == 403 {
            let account = super::common::search(&m3u8, &[r"/accounts/(\d+)/videos/"]).unwrap_or_else(|| BC_ACCOUNT.into());
            let bc = format!("https://players.brightcove.net/{account}/default_default/index.html?videoId={}", bc_id.unwrap());
            if let Extracted::Video(m) = crate::extract::sites::brightcove::extract(http, &crate::extract::util::smuggle_referer(&bc, url)).await? {
                formats = m.formats;
                subtitles = m.subtitles;
            }
        }
    }
    let ep = http.get_json(&api, &[]).await?;
    let mut m = video_info(&ep["data"][0]);
    m.webpage_url = url.to_string();
    m.formats = formats;
    m.subtitles = subtitles;
    if m.id.is_empty() {
        m.id = slug.to_string();
    }
    Ok(m)
}

fn entries_of(data: &Value, out: &mut Vec<Entry>) {
    for e in data["data"].as_array().into_iter().flatten() {
        let Some(link) = jstr(e, &["canonical_links", "self"]) else { continue };
        let m = video_info(e);
        out.push(Entry {
            url: url_join("https://www.roosterteeth.com", &link),
            id: Some(m.id).filter(|i| !i.is_empty()),
            title: Some(m.title).filter(|t| !t.is_empty()),
            duration: m.duration,
            uploader: m.channel,
        });
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match page(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Page::Episode(slug) => Ok(Extracted::Video(episode(http, url, &slug).await?)),
        Page::Series(series, season) => {
            let display = match season {
                Some(s) => format!("{series}-{s}"),
                None => series.clone(),
            };
            let seasons = http.get_json(&format!("{API_BASE}/api/v1/shows/{series}/seasons?order=asc&order_by"), &[]).await?;
            let mut entries = Vec::new();
            for s in seasons["data"].as_array().into_iter().flatten() {
                let Some(link) = jstr(s, &["links", "episodes"]) else { continue };
                let idx = jnum(s, &["attributes", "number"]).map(|n| n as u32);
                if season.is_some() && idx != season {
                    continue;
                }
                let sep = if link.contains('?') { '&' } else { '?' };
                let eps = http.get_json(&format!("{}{sep}per_page=1000", url_join(API_BASE, &link)), &[]).await?;
                entries_of(&eps, &mut entries);
            }
            if season.is_none() {
                let bonus = format!("{API_BASE}/api/v1/shows/{series}/bonus_features?order=asc&order_by&per_page=1000");
                if let Ok(b) = http.get_json(&bonus, &[]).await {
                    entries_of(&b, &mut entries);
                }
            }
            let show = entries.first().and_then(|e| e.uploader.clone());
            let title = match (show, season) {
                (Some(t), Some(s)) => format!("{t} - Season {s}"),
                (Some(t), None) => t,
                (None, _) => display.clone(),
            };
            Ok(Extracted::Playlist(Playlist {
                id: display,
                title,
                extractor: "RoosterTeethSeries".into(),
                webpage_url: url.to_string(),
                uploader: None,
                entries,
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_info() {
        assert!(matches!(page("http://roosterteeth.com/episode/million-dollars-but-season-2"), Some(Page::Episode(s)) if s == "million-dollars-but-season-2"));
        assert!(matches!(page("https://roosterteeth.com/watch/rwby-bonus-25"), Some(Page::Episode(_))));
        assert!(matches!(page("http://funhaus.roosterteeth.com/episode/funhaus-shorts-2016"), Some(Page::Episode(_))));
        assert!(matches!(page("https://roosterteeth.com/bonus-feature/camp-camp-soundtrack"), Some(Page::Episode(_))));
        assert!(matches!(page("https://roosterteeth.com/series/rwby?season=7"), Some(Page::Series(s, Some(7))) if s == "rwby"));
        assert!(matches!(page("https://roosterteeth.com/series/the-weird-place"), Some(Page::Series(_, None))));
        assert!(page("https://roosterteeth.com/").is_none());
        let d = serde_json::json!({"id":33,"uuid":"f2a9","attributes":{"title":"Yang Short","parent_content_id":"x","length":255,
            "original_air_date":"2017-10-14T15:00:00.000Z","genres":["Animation"],"number":55},
            "included":{"images":[{"type":"bonus_feature_image","attributes":{"thumb":"https://i/t.png","x":null}}]}});
        let m = video_info(&d);
        assert_eq!((m.id.as_str(), m.duration, m.upload_date.as_deref()), ("33-bonus", Some(255.0), Some("20171014")));
        assert_eq!(m.thumbnails.len(), 1);
    }
}
