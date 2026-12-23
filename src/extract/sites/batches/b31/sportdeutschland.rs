//! SportEurope.TV, formerly Sportdeutschland.TV (`sporteurope.tv/<channel>/<asset>`, `player.sporteurope.tv/<uuid>`):
//! the stateless asset API lists the asset's Mux videos (or its live stream); each plays from `stream.mux.com` with a
//! token from the asset-token endpoint. An asset with several parts is a playlist whose entries point back at the page
//! (`#dx-item=<n>`).
//!
//! The site has since moved to a new web app: its public asset API carries only metadata, and playback goes through
//! `asset-access`, which wants a signed-in viewer (answered LOGIN_REQUIRED unless `--cookies` give a session).

use crate::extract::util::{enc, jnum, jstr, path_parts, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;

const API: &str = "https://api.sporteurope.tv/api";
const ITEM: &str = "#dx-item=";

fn display_id(url: &str) -> Option<String> {
    let base = url.split('#').next().unwrap_or(url);
    let u = url::Url::parse(base).ok()?;
    let h = u.host_str()?;
    if h != "sporteurope.tv" && h != "player.sporteurope.tv" && h != "www.sporteurope.tv" {
        return None;
    }
    let p = path_parts(base);
    match p.as_slice() {
        [a] => Some(a.clone()),
        [a, b] => Some(format!("{a}/{b}")),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    display_id(url).is_some()
}

fn item(url: &str) -> Option<usize> {
    url.split_once(ITEM)?.1.parse().ok()
}

/// The playable parts of an asset: its live stream, else its videos.
fn parts(meta: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    if meta["livestream"].is_object() {
        out.push(meta["livestream"].clone());
    }
    out.extend(meta["videos"].as_array().cloned().unwrap_or_default());
    out.into_iter().filter(|v| jstr(v, &["src"]).is_some() && jstr(v, &["type"]).is_some()).collect()
}

fn title_of(meta: &Value) -> Option<String> {
    jstr(meta, &["title"]).or_else(|| jstr(meta, &["name"])).map(|t| t.trim().to_string())
}

async fn part_media(http: &Http, asset_id: &str, video: &Value, title: String, meta: &Value, url: &str) -> Result<Media> {
    let src = jstr(video, &["src"]).unwrap_or_default();
    let ty = jstr(video, &["type"]).unwrap_or_default();
    let t = http
        .get_json(
            &format!("{API}/web/personal/asset-token/{asset_id}?type={}&playback_id={}", enc(&ty), enc(&src)),
            &[("Referer", "https://sporteurope.tv/")],
        )
        .await?;
    let token = jstr(&t, &["token"]).ok_or_else(|| ExtractError::parse("SportEurope: no playback token"))?;
    let ts = jstr(video, &["created_at"]).and_then(|d| unix_from_iso(&d));
    Ok(Media {
        id: jstr(video, &["id"]).unwrap_or_else(|| src.clone()),
        title,
        extractor: "sporteurope".into(),
        webpage_url: url.to_string(),
        description: jstr(meta, &["description"]),
        channel: jstr(meta, &["profile", "name"]),
        channel_id: jstr(meta, &["profile", "id"]),
        duration: jnum(video, &["duration"]).filter(|d| *d > 0.0),
        timestamp: ts,
        upload_date: ts.map(crate::extract::util::date_from_unix),
        is_live: Some(ty == "mux_live"),
        formats: vec![Format::hls("hls", &format!("https://stream.mux.com/{src}.m3u8?token={}", enc(&token)))],
        ..Default::default()
    })
}

async fn from_stateless(http: &Http, meta: &Value, url: &str) -> Result<Extracted> {
    let asset_id = jstr(meta, &["id"]).or_else(|| jstr(meta, &["uuid"])).ok_or_else(|| ExtractError::parse("SportEurope: no asset id"))?;
    let title = title_of(meta).unwrap_or_else(|| asset_id.clone());
    let list = parts(meta);
    let page = url.split('#').next().unwrap_or(url);
    match (list.len(), item(url)) {
        (0, _) => Err(ExtractError::unavailable("SportEurope: no video for this asset yet")),
        (1, _) => {
            let mut m = part_media(http, &asset_id, &list[0], title, meta, page).await?;
            m.id = asset_id;
            Ok(Extracted::Video(m))
        }
        (_, Some(n)) => {
            let v = list.get(n.wrapping_sub(1)).ok_or_else(|| ExtractError::unavailable("SportEurope: no such part"))?;
            Ok(Extracted::Video(part_media(http, &asset_id, v, format!("{title} Part {n}"), meta, page).await?))
        }
        (count, None) => Ok(Extracted::Playlist(Playlist {
            id: asset_id,
            title: title.clone(),
            extractor: "sporteurope".into(),
            webpage_url: page.to_string(),
            uploader: jstr(meta, &["profile", "name"]),
            entries: (1..=count)
                .map(|n| Entry { url: format!("{page}{ITEM}{n}"), title: Some(format!("{title} Part {n}")), ..Default::default() })
                .collect(),
        })),
    }
}

/// Every `.m3u8` link anywhere in a JSON answer.
fn m3u8_links(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::String(s) if s.starts_with("http") && s.contains(".m3u8") => out.push(s.clone()),
        Value::Array(a) => a.iter().for_each(|x| m3u8_links(x, out)),
        Value::Object(o) => o.values().for_each(|x| m3u8_links(x, out)),
        _ => {}
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let display = display_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let path: String = display.split('/').map(enc).collect::<Vec<_>>().join("/");
    let (status, meta) = http.get_json_status(&format!("{API}/stateless/frontend/assets/{path}?access_token=true"), &[]).await?;
    if status < 400 {
        return from_stateless(http, &meta, url).await;
    }
    // The new web app: public metadata, then the viewer's access.
    let (status, asset) = http.get_json_status(&format!("{API}/web/public/assets/{path}"), &[]).await?;
    if status >= 400 {
        return Err(ExtractError::unavailable("SportEurope: this asset does not exist"));
    }
    let id = jstr(&asset, &["id"]).ok_or_else(|| ExtractError::parse("SportEurope: no asset id"))?;
    let (status, access) = http
        .get_json_status(&format!("{API}/web/personal/asset-access/{id}"), &[("Referer", "https://sporteurope.tv/"), ("Accept", "application/json")])
        .await?;
    if status == 401 || status == 403 {
        return Err(ExtractError::login("SportEurope: playback needs a signed-in sporteurope.tv account (use --cookies)"));
    }
    if !parts(&access).is_empty() {
        let mut merged = asset.clone();
        if let (Some(m), Some(a)) = (merged.as_object_mut(), access.as_object()) {
            for k in ["videos", "livestream"] {
                if let Some(v) = a.get(k) {
                    m.insert(k.into(), v.clone());
                }
            }
        }
        return from_stateless(http, &merged, url).await;
    }
    let mut links = Vec::new();
    m3u8_links(&access, &mut links);
    let Some(hls) = links.first() else {
        return Err(ExtractError::login("SportEurope: no stream for this viewer; the asset may need a purchase or a signed-in account (use --cookies)"));
    };
    Ok(Extracted::Video(Media {
        id,
        title: title_of(&asset).unwrap_or_else(|| display.clone()),
        extractor: "sporteurope".into(),
        webpage_url: url.to_string(),
        description: jstr(&asset, &["description"]),
        channel: jstr(&asset, &["profile", "name"]),
        channel_id: jstr(&asset, &["profile", "id"]),
        duration: jnum(&asset, &["duration_in_seconds"]).filter(|d| *d > 0.0),
        is_live: asset["currently_live"].as_bool(),
        formats: vec![Format::hls("hls", hls)],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(
            display_id("https://sporteurope.tv/rostock-griffins/gfl2-rostock-griffins-vs-elmshorn-fighting-pirates").as_deref(),
            Some("rostock-griffins/gfl2-rostock-griffins-vs-elmshorn-fighting-pirates")
        );
        assert_eq!(display_id("https://player.sporteurope.tv/9e9619c4-7d77-43c4-926d-49fb57dc06dc").as_deref(), Some("9e9619c4-7d77-43c4-926d-49fb57dc06dc"));
        assert_eq!(item("https://sporteurope.tv/a/b#dx-item=2"), Some(2));
        assert!(!matches("https://sporteurope.tv/"));
        assert!(!matches("https://sportdeutschland.tv/a/b"));
    }

    #[test]
    fn asset_parts() {
        let m: Value = serde_json::from_str(r#"{"id":"9f63","title":" Volleyball ","livestream":null,"videos":[{"id":"a","src":"x","type":"mux_vod"},{"id":"b","src":"y","type":"mux_vod"},{"id":"c"}]}"#).unwrap();
        assert_eq!(parts(&m).len(), 2);
        assert_eq!(title_of(&m).as_deref(), Some("Volleyball"));
        let live: Value = serde_json::from_str(r#"{"livestream":{"id":"l","src":"z","type":"mux_live"},"videos":[]}"#).unwrap();
        assert_eq!(jstr(&parts(&live)[0], &["type"]).as_deref(), Some("mux_live"));
        let mut out = Vec::new();
        m3u8_links(&serde_json::json!({"a":{"hls":"https://s/x.m3u8"}}), &mut out);
        assert_eq!(out, vec!["https://s/x.m3u8"]);
    }
}
