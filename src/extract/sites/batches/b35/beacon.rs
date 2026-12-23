//! Beacon (`beacon.tv/content/<slug>`, Critical Role's service): the page's Apollo state holds the content and its
//! JW Player setup (video or podcast); members-only content has none without a signed-in session (`--cookies`).

use super::common::{jw_media, next_data, re};
use crate::extract::util::{date_from_unix, jstr, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Http, Result};
use serde_json::Value;
use std::sync::OnceLock;

fn slug(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?beacon\.tv/content/([\w-]+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    slug(url).is_some()
}

fn content<'a>(nd: &'a Value, slug: &str) -> Option<&'a Value> {
    nd["props"]["pageProps"]["__APOLLO_STATE__"].as_object()?.iter().find(|(k, v)| k.starts_with("Content:") && v["slug"] == slug).map(|(_, v)| v)
}

/// The JW Player setup the content carries (`contentVideo.video.videoData` or `contentPodcast.podcast.audioData`).
fn player(c: &Value) -> Option<Value> {
    [&c["contentVideo"]["video"]["videoData"], &c["contentPodcast"]["podcast"]["audioData"]]
        .into_iter()
        .find_map(|s| serde_json::from_str::<Value>(s.as_str()?).ok().filter(Value::is_object))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let slug = slug(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http.get_text(url, &[]).await?;
    let nd = next_data(&page).ok_or_else(|| ExtractError::parse("Beacon: no page data"))?;
    let c = content(&nd, &slug).ok_or_else(|| ExtractError::unavailable("Beacon: no content on this page"))?;
    let Some(jw) = player(c) else {
        if !matches!(c["contentType"].as_str(), Some("videoPodcast" | "video" | "podcast")) {
            return Err(ExtractError::unavailable("Beacon: this content is not a video or podcast"));
        }
        if c["contentTier"]["__ref"] != "MemberTier:65b258d178f89be87b4dc0a4" {
            return Err(ExtractError::login("Beacon: this video/podcast is for members only (sign in and pass --cookies)"));
        }
        return Err(ExtractError::parse("Beacon: no player data for this content"));
    };
    let mut m = jw_media(&jw, &slug, "BeaconTv", url, url)?;
    m.id = slug;
    if let Some(t) = jstr(c, &["title"]) {
        m.title = t;
    }
    m.description = jstr(c, &["description"]).or(m.description);
    if let Some(ts) = jstr(c, &["publishedAt"]).and_then(|t| unix_from_iso(&t)) {
        m.timestamp = Some(ts);
        m.upload_date = Some(date_from_unix(ts));
    }
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links_and_state() {
        assert_eq!(slug("https://beacon.tv/content/welcome-to-beacon").as_deref(), Some("welcome-to-beacon"));
        let nd = json!({"props": {"pageProps": {"__APOLLO_STATE__": {
            "Content:1": {"slug": "other"},
            "Content:2": {"slug": "x", "contentVideo": {"video": {"videoData": "{\"playlist\":[{\"sources\":[{\"file\":\"https://cdn.jwplayer.com/manifests/a.m3u8\"}]}]}"}}}
        }}}});
        let c = content(&nd, "x").unwrap();
        assert_eq!(player(c).unwrap()["playlist"][0]["sources"][0]["file"], "https://cdn.jwplayer.com/manifests/a.m3u8");
    }
}
