//! WimTV (yt-dlp's WimTV): `platform.wim.tv/embed/?vod=<uuid>` (or `?live=`/`?cast=`) and
//! `platform.wim.tv/#/webtv/<channel>/<vod|live|cast>/<uuid>`. The player's public app credentials (read from its
//! own `wim-rest.js`) buy a client-credentials token, and `/api/public/<vod|live/channel|cast/channel>/<uuid>/play`
//! answers with the HLS source and the item's details; a refusal comes with a JSON `message`.

use super::common::{post_any_status, rx, search};
use crate::extract::util::{jstr, parse_duration};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::{json, Value};

fn parse(url: &str) -> Option<(String, String)> {
    let c = rx(r"^https?://platform\.wim\.tv/(?:(?:embed/)?\?|#/webtv/.+?/)(vod|live|cast)[=/]([\da-f]{8}-[\da-f]{4}-[\da-f]{4}-[\da-f]{4}-[\da-f]{12})").captures(url)?;
    Some((c[1].to_string(), c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    parse(url).is_some()
}

/// (app credentials, thumbnail host, thumbnail path) from the player's scripts.
async fn player_data(http: &Http) -> Result<(String, Option<String>, String)> {
    let (_, rest) = http.get_text("https://platform.wim.tv/common/libs/player/wimtv/wim-rest.js", &[]).await?;
    let auth = search(&rest, &[r#"appAuth = "(.+?)""#]).ok_or_else(|| ExtractError::parse("WimTV: no app credentials in the player"))?;
    let cfg = http.get_text("https://platform.wim.tv/common/config/endpointconfig.js", &[]).await.map(|(_, b)| b).unwrap_or_default();
    let thumb_host = search(&cfg, &[r#"PRODUCTION_HOSTNAME_THUMB = "(.+?)""#]);
    let thumb_path = search(&cfg, &[r#"PRODUCTION_HOSTNAME_THUMB\s*\+\s*"(.+?)""#]).unwrap_or_default();
    Ok((auth, thumb_host, thumb_path))
}

fn hls_links(play: &Value) -> Vec<String> {
    play["srcs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|s| s["mimeType"].as_str() == Some("application/x-mpegurl"))
        .filter_map(|s| s["uniqueStreamer"].as_str().filter(|u| u.starts_with("http")).map(str::to_string))
        .collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (kind, id) = parse(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let live = kind != "vod";
    let path = if live { format!("{kind}/channel") } else { "vod".into() };
    let (auth, thumb_host, thumb_path) = player_data(http).await?;
    let basic = format!("Basic {auth}");
    let (_, tok) = post_any_status(http, "https://platform.wim.tv/wimtv-server/oauth/token", &[("grant_type", "client_credentials")], None, &[("Authorization", &basic)]).await?;
    let token = jstr(&tok, &["access_token"]).ok_or_else(|| ExtractError::parse("WimTV: access token not generated"))?;
    let bearer = format!("Bearer {token}");
    let (status, play) = post_any_status(
        http,
        &format!("https://platform.wim.tv/wimtv-server/api/public/{path}/{id}/play"),
        &[],
        Some(&json!({})),
        &[("Authorization", &bearer)],
    )
    .await?;
    if status >= 400 {
        let msg = jstr(&play, &["message"]).unwrap_or_else(|| format!("the play API answered {status}"));
        return Err(match status {
            404 => ExtractError::new("NOT_FOUND", format!("WimTV: {msg}")),
            _ => ExtractError::unavailable(format!("WimTV: {msg}")),
        });
    }
    let links = hls_links(&play);
    if links.is_empty() {
        return Err(ExtractError::unavailable("WimTV: no HLS source (only RTMP, which dx doesn't play)"));
    }
    let res = &play["resource"];
    let thumbnail = match (jstr(res, &["thumbnailId"]), thumb_host) {
        (Some(t), Some(h)) => Some(format!("{h}{thumb_path}/asset/thumbnail/{t}/720")),
        _ => None,
    };
    Ok(Extracted::Video(Media {
        title: jstr(res, &["title"]).or_else(|| jstr(res, &["name"])).unwrap_or_else(|| id.clone()),
        id,
        extractor: "WimTV".into(),
        webpage_url: url.into(),
        duration: jstr(res, &["duration"]).and_then(|d| parse_duration(&d)),
        description: jstr(res, &["description"]),
        thumbnail,
        is_live: Some(live),
        formats: links.iter().enumerate().map(|(i, u)| Format::hls(if i == 0 { "hls" } else { "hls-2" }, u)).collect(),
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_sources() {
        assert_eq!(parse("https://platform.wim.tv/embed/?vod=db29fb32-bade-47b6-a3a6-cb69fe80267a"), Some(("vod".into(), "db29fb32-bade-47b6-a3a6-cb69fe80267a".into())));
        assert_eq!(parse("https://platform.wim.tv/embed/?live=28e22c22-49db-40f3-8c37-8cbb0ff44556&autostart=true").map(|p| p.0), Some("live".into()));
        assert_eq!(parse("https://platform.wim.tv/#/webtv/renzoarborechannel/cast/f47e0d15-5b45-455e-bf0d-dba8ffa96365"), Some(("cast".into(), "f47e0d15-5b45-455e-bf0d-dba8ffa96365".into())));
        assert!(!matches("https://platform.wim.tv/#/webtv/automotornews"));
        let p = json!({"srcs": [{"mimeType": "application/x-mpegurl", "uniqueStreamer": "https://w.wim.tv/x/playlist.m3u8"}, {"mimeType": "video/flash", "uniqueStreamer": "rtmp://w/x"}]});
        assert_eq!(hls_links(&p), vec!["https://w.wim.tv/x/playlist.m3u8"]);
    }
}
