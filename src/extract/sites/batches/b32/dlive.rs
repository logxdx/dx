//! DLive: past broadcasts (`dlive.tv/p/<user>+<id>`) and live channels (`dlive.tv/<display name>`), both from the
//! GraphQL API at `graphigo.prd.dlive.tv`. A channel that is not streaming answers NOT_LIVE.

use super::common::re;
use crate::extract::util::{date_from_unix, jnum, jstr};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::{json, Value};
use std::sync::OnceLock;

const API: &str = "https://graphigo.prd.dlive.tv/";

fn vod(url: &str) -> Option<(String, String)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"^https?://(?:www\.)?dlive\.tv/p/(.+?)\+([^/?#&]+)").captures(url)?;
    Some((c[1].to_string(), c[2].to_string()))
}

/// A channel page (`dlive.tv/<name>`); the site's own pages are not channels.
fn stream(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"^https?://(?:www\.)?dlive\.tv/([\w.-]+)/?(?:[?#]|$)").captures(url)?;
    let name = c[1].to_string();
    const SITE: &[&str] = &["p", "c", "s", "u", "o", "browse", "following", "explore", "search", "settings", "dashboard", "wallet", "about", "terms", "privacy", "help", "partner", "creator", "categories", "category", "faq"];
    (!SITE.contains(&name.to_ascii_lowercase().as_str())).then_some(name)
}

pub fn matches(url: &str) -> bool {
    vod(url).is_some() || stream(url).is_some()
}

fn gql_str(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

async fn gql(http: &Http, query: String) -> Result<Value> {
    let v = http.post_json(API, &json!({ "query": query }), &[]).await?;
    if let Some(e) = v["errors"].as_array().and_then(|a| a.first()) {
        return Err(ExtractError::new("EXTRACTOR_FAILED", format!("DLive: {}", jstr(e, &["message"]).unwrap_or_default())));
    }
    Ok(v)
}

fn vod_media(b: &Value, user: &str, id: &str, url: &str) -> Result<Media> {
    let title = jstr(b, &["title"]).ok_or_else(|| ExtractError::unavailable("DLive: this broadcast is gone"))?;
    let play = jstr(b, &["playbackUrl"]).ok_or_else(|| ExtractError::unavailable("DLive: no playback link"))?;
    let ts = jnum(b, &["createdAt"]).map(|n| (n / 1000.0) as i64);
    Ok(Media {
        id: id.to_string(),
        title,
        extractor: "dlive:vod".into(),
        webpage_url: url.to_string(),
        uploader_id: Some(user.to_string()),
        description: jstr(b, &["content"]),
        thumbnail: jstr(b, &["thumbnailUrl"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jnum(b, &["length"]),
        view_count: jnum(b, &["viewCount"]).map(|n| n as u64),
        formats: vec![Format::hls("hls", &play)],
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some((user, id)) = vod(url) {
        let q = format!(
            "query {{\n  pastBroadcast(permlink:\"{}+{}\") {{\n    content\n    createdAt\n    length\n    playbackUrl\n    title\n    thumbnailUrl\n    viewCount\n  }}\n}}",
            gql_str(&user),
            gql_str(&id)
        );
        let v = gql(http, q).await?;
        return Ok(Extracted::Video(vod_media(&v["data"]["pastBroadcast"], &user, &id, url)?));
    }
    let name = stream(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let q = format!(
        "query {{\n  userByDisplayName(displayname:\"{}\") {{\n    livestream {{\n      content\n      createdAt\n      title\n      thumbnailUrl\n      watchingCount\n    }}\n    username\n  }}\n}}",
        gql_str(&name)
    );
    let v = gql(http, q).await?;
    let user = &v["data"]["userByDisplayName"];
    let username = jstr(user, &["username"]).ok_or_else(|| ExtractError::unavailable(format!("DLive: no channel named {name}")))?;
    let live = &user["livestream"];
    if !live.is_object() {
        return Err(ExtractError::new("NOT_LIVE", format!("DLive: {name} is not live now")));
    }
    let ts = jnum(live, &["createdAt"]).map(|n| (n / 1000.0) as i64);
    Ok(Extracted::Video(Media {
        id: name.clone(),
        title: jstr(live, &["title"]).unwrap_or_else(|| name.clone()),
        extractor: "dlive:stream".into(),
        webpage_url: url.to_string(),
        uploader: Some(name),
        uploader_id: Some(username.clone()),
        description: jstr(live, &["content"]),
        thumbnail: jstr(live, &["thumbnailUrl"]),
        timestamp: ts,
        view_count: jnum(live, &["watchingCount"]).map(|n| n as u64),
        is_live: Some(true),
        formats: vec![Format::hls("hls", &format!("https://live.prd.dlive.tv/hls/live/{username}.m3u8"))],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_answer() {
        assert_eq!(vod("https://dlive.tv/p/pdp+3mTzOl4WR"), Some(("pdp".into(), "3mTzOl4WR".into())));
        assert_eq!(vod("https://dlive.tv/p/pdpreplay+D-RD-xSZg"), Some(("pdpreplay".into(), "D-RD-xSZg".into())));
        assert_eq!(stream("https://dlive.tv/pewdiepie"), Some("pewdiepie".into()));
        assert!(stream("https://dlive.tv/p/pdp+3mTzOl4WR").is_none());
        assert!(stream("https://dlive.tv/browse").is_none());
        let b = json!({"title": "Minecraft with james charles epic", "playbackUrl": "https://x/v.m3u8", "createdAt": "1562011015000"});
        let m = vod_media(&b, "pdp", "3mTzOl4WR", "u").unwrap();
        assert_eq!(m.upload_date.as_deref(), Some("20190701"));
        assert_eq!(gql_str(r#"a"b"#), r#"a\"b"#);
    }
}
