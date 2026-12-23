//! La Xarxa Més (`www.laxarxames.cat/[...]/player/<id>`, `.../movie-details/<id>`): every video is for signed-in
//! users. The site keeps its sign-in in browser storage, not cookies, so its bearer token is passed as
//! `--add-header "Authorization: Bearer <token>"`; the media API then names the Brightcove video, handed to the
//! Brightcove extractor. Without a token: LOGIN_REQUIRED.

use super::common::re;
use crate::extract::util::jstr;
use crate::extract::{ExtractError, Extracted, Http, Result};
use serde_json::{json, Value};
use std::sync::OnceLock;

const ACCOUNT: &str = "5779379807001";

fn media_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?laxarxames\.cat/(?:[^/?#]+/)*?(?:player|movie-details)/(\d+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    media_id(url).is_some()
}

fn bearer(http: &Http) -> Option<String> {
    http.extra_headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("authorization")).map(|(_, v)| v.clone())
}

/// The Brightcove player link of a `GetMediaPlayInfo` answer.
fn brightcove_link(info: &Value) -> Result<String> {
    let video = jstr(info, &["ContentUrl"]).filter(|c| !c.is_empty()).ok_or_else(|| ExtractError::unavailable("La Xarxa Més: no video found"))?;
    Ok(format!("https://players.brightcove.net/{ACCOUNT}/default_default/index.html?videoId={video}"))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = media_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let Some(auth) = bearer(http) else {
        return Err(ExtractError::login(
            "La Xarxa Més: videos are for signed-in users; pass the site's token as --add-header \"Authorization: Bearer <token>\"",
        ));
    };
    let body = json!({"MediaId": id.parse::<u64>().unwrap_or(0), "StreamType": "MAIN"});
    let info = http
        .post_json("https://api.laxarxames.cat/Media/GetMediaPlayInfo", &body, &[("Authorization", &auth), ("X-Tenantorigin", "https://laxarxames.cat")])
        .await
        .map_err(|e| if e.message.contains("401") { ExtractError::login("La Xarxa Més: the token was refused (expired?)") } else { e })?;
    Ok(Extracted::Url { url: brightcove_link(&info)? })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_api() {
        assert_eq!(media_id("https://www.laxarxames.cat/player/3459421").as_deref(), Some("3459421"));
        assert_eq!(media_id("https://www.laxarxames.cat/ca/esports/movie-details/3459421").as_deref(), Some("3459421"));
        assert!(!matches("https://www.laxarxames.cat/"));
        assert_eq!(
            brightcove_link(&json!({"ContentUrl": "6339612436112"})).unwrap(),
            "https://players.brightcove.net/5779379807001/default_default/index.html?videoId=6339612436112"
        );
        assert!(brightcove_link(&json!({})).is_err());
    }
}
