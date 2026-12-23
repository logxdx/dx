//! ULIZA, a Japanese video platform: player scripts (`player-api.p.uliza.jp/v1/players/...?name=<name>`), whose
//! signed HLS link names the video (`ss=`), and ULIZA Portal pages (`ulizaportal.jp/pages/<uuid>`, with an optional
//! signed expiry), which load a player script.

use super::common::{re, search};
use crate::extract::util::{html_title, query_param};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use std::sync::OnceLock;

fn player_name(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https://player-api\.p\.uliza\.jp/v1/players/[^?#]+\?(?:[^#]*&)?name=([^#&]+)").captures(url).map(|c| c[1].to_string())
}

fn portal_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?ulizaportal\.jp/pages/([\da-f]{8}-(?:[\da-f]{4}-){3}[\da-f]{12})").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    player_name(url).is_some() || portal_id(url).is_some()
}

async fn player(http: &Http, url: &str, name: &str, webpage: &str) -> Result<Media> {
    let (_, js) = http.get_text(url, &[("Referer", "https://player-api.p.uliza.jp/")]).await?;
    let m3u8 = search(&js, &[r#"["'](https://vms-api\.p\.uliza\.jp/v1/prog-index\.m3u8[^"']+)"#])
        .ok_or_else(|| ExtractError::unavailable("ULIZA: the player names no stream (expired or private)"))?;
    let id = query_param(&m3u8, "ss").unwrap_or_else(|| name.to_string());
    Ok(Media { title: id.clone(), id, extractor: "UlizaPlayer".into(), webpage_url: webpage.into(), formats: vec![Format::hls("hls", &m3u8)], ..Default::default() })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(name) = player_name(url) {
        return player(http, url, &name, url).await.map(Extracted::Video);
    }
    portal_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    if let Some(exp) = query_param(url, "expires").and_then(|e| e.parse::<u64>().ok()) {
        if exp <= super::common::now() {
            return Err(ExtractError::unavailable("ULIZA Portal: the link is expired"));
        }
    }
    let (_, page) = http.get_text(url, &[]).await?;
    let script = search(&page, &[r#"<script [^>]*\bsrc="(https://player-api\.p\.uliza\.jp/v1/players/[^"]+)""#])
        .map(|s| crate::extract::util::html_unescape(&s))
        .ok_or_else(|| ExtractError::unavailable("ULIZA Portal: no player on this page"))?;
    let name = player_name(&script).unwrap_or_default();
    let mut m = player(http, &script, &name, url).await?;
    m.extractor = "UlizaPortal".into();
    if let Some(t) = html_title(&page) {
        m.title = t;
    }
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(
            player_name("https://player-api.p.uliza.jp/v1/players/timeshift-disabled/pia/admin?type=normal&playerobjectname=ulizaPlayer&name=livestream01_dvr&repeatable=true").as_deref(),
            Some("livestream01_dvr")
        );
        assert_eq!(portal_id("https://ulizaportal.jp/pages/005f18b7-e810-5618-cb82-0987c5755d44").as_deref(), Some("005f18b7-e810-5618-cb82-0987c5755d44"));
        assert!(!matches("https://player-api.p.uliza.jp/v1/players/x/y/admin?type=normal"));
    }
}
