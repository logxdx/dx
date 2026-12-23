//! FOX Sports clips (`foxsports.com/watch/<id>`): FOX's player API names an Uplynk preplay link, which dx's Uplynk
//! extractor plays; the page's JSON-LD gives the title and thumbnail when the API doesn't.

use crate::extract::sites::uplynk;
use crate::extract::util::{json_ld, jstr, smuggle_referer};
use crate::extract::{ExtractError, Extracted, Http, Result};
use regex::Regex;
use std::sync::OnceLock;

fn re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^https?://(?:www\.)?foxsports\.com/watch/(?P<id>[\w-]+)").unwrap())
}

pub fn matches(url: &str) -> bool {
    re().is_match(url)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = re().captures(url).map(|c| c["id"].to_string()).ok_or_else(|| ExtractError::unsupported(url))?;
    let page = http.get_text(url, &[]).await.map(|(_, p)| p).unwrap_or_default();
    let ld = json_ld(&page).into_iter().find(|v| jstr(v, &["@type"]).as_deref() == Some("VideoObject"));
    let data = http
        .get_json(&format!("https://api3.fox.com/v2.0/vodplayer/sportsclip/{id}"), &[("x-api-key", "cf289e299efdfa39fb6316f259d1de93")])
        .await
        .map_err(|e| match e.code {
            "NETWORK" => ExtractError::new("NETWORK", format!("FOX Sports: the player API didn't answer ({}); it may serve only the US", e.message)),
            _ => e,
        })?;
    let api_url = jstr(&data, &["url"]).ok_or_else(|| ExtractError::unavailable("FOX Sports: no stream for this clip"))?;
    // The API's link redirects to the Uplynk preplay JSON.
    let (preplay, _, _) = http.probe(&api_url, &[]).await?;
    if !uplynk::matches(&preplay) {
        return Err(ExtractError::parse(format!("FOX Sports: unexpected stream link {preplay}")));
    }
    let mut out = uplynk::extract(http, &smuggle_referer(&preplay, "https://www.foxsports.com/")).await?;
    if let Extracted::Video(m) = &mut out {
        if let Some(t) = jstr(&data, &["name"]).or_else(|| ld.as_ref().and_then(|l| jstr(l, &["name"]))) {
            m.title = t;
        }
        if m.thumbnail.is_none() {
            m.thumbnail = ld.as_ref().and_then(|l| jstr(l, &["thumbnailUrl"]).or(jstr(l, &["thumbnailUrl", "0"])));
        }
        m.description = m.description.take().or_else(|| jstr(&data, &["description"]));
        m.extractor = "FoxSports".into();
        m.webpage_url = url.into();
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    #[test]
    fn urls() {
        assert!(super::matches("https://www.foxsports.com/watch/play-612168c6700004b"));
        assert!(!super::matches("https://www.foxsports.com/nfl/scores"));
    }
}
