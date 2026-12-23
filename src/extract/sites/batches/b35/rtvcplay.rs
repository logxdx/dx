//! RTVC Play (Colombia's public broadcaster): site pages (`rtvcplay.co/<category>/[...]/<slug>`: a video, a live
//! channel under `en-vivo`, or a programme/podcast as a playlist, from `window.__RTVCPLAY_STATE__`), player embeds
//! (`rtvcplay.co/embed/<id>`) and the live Kaltura pages (`media.rtvc.gov.co/kalturartvc/<page>`), whose player setup
//! names the HLS sources.

use super::common::{clean_html, js_object_after, re, search};
use crate::extract::util::{jstr, url_join};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;
use std::sync::OnceLock;

#[derive(Debug, PartialEq)]
enum Kind {
    Page(String, String),
    Embed(String),
    Kaltura(String),
}

fn kind(url: &str) -> Option<Kind> {
    static EMBED: OnceLock<regex::Regex> = OnceLock::new();
    static PAGE: OnceLock<regex::Regex> = OnceLock::new();
    static KALTURA: OnceLock<regex::Regex> = OnceLock::new();
    if let Some(c) = re(&EMBED, r"^https?://(?:www\.)?rtvcplay\.co/embed/([\w-]+)").captures(url) {
        return Some(Kind::Embed(c[1].to_string()));
    }
    if let Some(c) = re(&KALTURA, r"^https?://media\.rtvc\.gov\.co/kalturartvc/([\w-]+)").captures(url) {
        return Some(Kind::Kaltura(c[1].to_string()));
    }
    let c = re(&PAGE, r"^https?://(?:www\.)?rtvcplay\.co/([^/?#]+)/(?:[^?#]+/)?([\w-]+)").captures(url)?;
    (&c[1] != "embed").then(|| Kind::Page(c[1].to_string(), c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// The HLS and file sources of a Kaltura player setup (`sources: {hls: [{url, mimetype}], ...}`).
fn player_formats(cfg: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    for (_, list) in cfg["sources"].as_object().into_iter().flatten() {
        for s in list.as_array().into_iter().flatten() {
            let Some(u) = jstr(s, &["url"]).filter(|u| u.starts_with("http")) else { continue };
            let mime = jstr(s, &["mimetype"]).unwrap_or_default().to_ascii_lowercase();
            if mime.contains("mpegurl") || u.contains(".m3u8") {
                out.push(Format::hls("hls", &u));
            } else {
                let ext = crate::extract::util::url_ext(&u).unwrap_or_else(|| "mp4".into());
                out.push(Format::http(&ext, &u, &ext));
            }
        }
    }
    out
}

/// The player setup of an embed page: `var config = {...}`, or the object passed to `setMedia({...})`.
fn player_config(page: &str) -> Option<Value> {
    let joined = page.replace("\" + \"", "").replace("\"+\"", "");
    js_object_after(&joined, r"(?:var|let|const)\s+config\s*=").or_else(|| js_object_after(&joined, r"\.setMedia\("))
}

async fn page(http: &Http, url: &str, category: &str, slug: &str) -> Result<Extracted> {
    let (_, html) = http.get_text(url, &[]).await?;
    let state = js_object_after(&html, r"window\.__RTVCPLAY_STATE__\s*=").ok_or_else(|| ExtractError::parse("RTVC Play: no page data"))?;
    let c = &state["content"]["currentContent"];
    if let Some(body) = jstr(c, &["error", "routerContent", "body"]) {
        let msg = serde_json::from_str::<Value>(&body).ok().and_then(|v| jstr(&v, &["message"])).unwrap_or(body);
        return Err(ExtractError::login(format!("RTVC Play: {msg} (this content may need a signed-in session or a Colombian connection)")));
    }
    let hls = match jstr(c, &["video", "assetid"]) {
        Some(asset) => jstr(c, &["base_url_hls"]).map(|b| b.replace("[node:field_asset_id]", &asset)),
        None => jstr(c, &["channel", "hls"]),
    };
    let title = jstr(c, &["title"]);
    let description = jstr(c, &["description"]).map(|d| clean_html(&d));
    if let Some(hls) = hls {
        return Ok(Extracted::Video(Media {
            id: slug.into(),
            title: title.unwrap_or_else(|| slug.into()),
            extractor: "RTVCPlay".into(),
            webpage_url: url.into(),
            description,
            is_live: Some(category == "en-vivo"),
            formats: vec![Format::hls("hls", &hls)],
            ..Default::default()
        }));
    }
    let seasons = c["widgets"].as_array().into_iter().flatten().find(|w| w["type"] == "seasonList").map(|w| w["contents"].clone());
    let entries: Vec<Entry> = match seasons.as_ref().and_then(Value::as_array) {
        Some(seasons) => seasons
            .iter()
            .flat_map(|s| s["contents"].as_array().cloned().unwrap_or_default())
            .filter_map(|e| Some(Entry { url: url_join(url, &jstr(&e, &["slug"])?), title: jstr(&e, &["title"]), ..Default::default() }))
            .collect(),
        None => {
            let audios = c["audios"].as_array().filter(|a| !a.is_empty()).ok_or_else(|| ExtractError::unavailable("RTVC Play: no video, programme or podcast on this page"))?;
            audios.iter().filter_map(|e| Some(Entry { url: jstr(e, &["file"])?, title: jstr(e, &["title"]), ..Default::default() })).collect()
        }
    };
    Ok(Extracted::Playlist(Playlist { id: slug.into(), title: title.unwrap_or_else(|| slug.into()), extractor: "RTVCPlay".into(), webpage_url: url.into(), uploader: None, entries }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Page(category, slug) => page(http, url, &category, &slug).await,
        Kind::Embed(id) => {
            let (_, html) = http.get_text(url, &[]).await?;
            let cfg = player_config(&html).ok_or_else(|| ExtractError::parse("RTVC Play: no player setup in this embed"))?;
            let formats = player_formats(&cfg);
            if formats.is_empty() {
                return Err(ExtractError::unavailable("RTVC Play: no stream in this embed"));
            }
            let asset = jstr(&cfg, &["rtvcplay", "assetid"]).or_else(|| search(&html, &[r#"assetId\s*:\s*["'](\d+)"#]));
            let meta = match asset {
                Some(a) => http.get_json(&format!("https://cms.rtvcplay.co/api/v1/video/asset-id/{a}"), &[]).await.unwrap_or(Value::Null),
                None => Value::Null,
            };
            Ok(Extracted::Video(Media {
                title: jstr(&meta, &["title"]).unwrap_or(id.clone()),
                id,
                extractor: "RTVCPlayEmbed".into(),
                webpage_url: url.into(),
                description: jstr(&meta, &["description"]).map(|d| clean_html(&d)),
                formats,
                ..Default::default()
            }))
        }
        Kind::Kaltura(id) => {
            let (_, html) = http.get_text(url, &[]).await?;
            let cfg = player_config(&html).ok_or_else(|| ExtractError::parse("RTVC: no player setup on this page"))?;
            let mut formats = player_formats(&cfg);
            let meta = match jstr(&cfg, &["rtvcplay", "channelId"]) {
                Some(ch) => http.get_json(&format!("https://cms.rtvcplay.co/api/v1/taxonomy_term/streaming/{ch}"), &[]).await.unwrap_or(Value::Null),
                None => Value::Null,
            };
            if let Some(h) = jstr(&meta, &["channel", "hls"]).filter(|h| !formats.iter().any(|f| &f.url == h)) {
                formats.push(Format::hls("hls-cms", &h));
            }
            if formats.is_empty() {
                return Err(ExtractError::unavailable("RTVC: no stream on this page"));
            }
            Ok(Extracted::Video(Media {
                title: jstr(&meta, &["title"]).unwrap_or(id.clone()),
                id,
                extractor: "RTVCKaltura".into(),
                webpage_url: url.into(),
                description: jstr(&meta, &["description"]).map(|d| clean_html(&d)),
                is_live: Some(true),
                formats,
                ..Default::default()
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_config() {
        assert_eq!(kind("https://www.rtvcplay.co/en-vivo/canal-institucional"), Some(Kind::Page("en-vivo".into(), "canal-institucional".into())));
        assert_eq!(
            kind("https://www.rtvcplay.co/competencias-basicas-ciudadanas-y-socioemocionales/profe-en-tu-casa/james-regresa-clases-28022022"),
            Some(Kind::Page("competencias-basicas-ciudadanas-y-socioemocionales".into(), "james-regresa-clases-28022022".into()))
        );
        assert_eq!(kind("https://www.rtvcplay.co/embed/72b0e699-248b-4929-a4a8-3782702fa7f9"), Some(Kind::Embed("72b0e699-248b-4929-a4a8-3782702fa7f9".into())));
        assert_eq!(kind("https://media.rtvc.gov.co/kalturartvc/indexSC.html"), Some(Kind::Kaltura("indexSC".into())));
        assert_eq!(kind("https://www.rtvcplay.co/"), None);
        let embed = r#"kalturaPlayer.setMedia({ sources: { hls: [{ mimetype: 'application/x-mpegurl', url: "https://vod.rtvcplay.co/RTVCPlay-vod/smil:497115.smil/playlist.m3u8" }] } });"#;
        let f = player_formats(&player_config(embed).unwrap());
        assert_eq!(f[0].url, "https://vod.rtvcplay.co/RTVCPlay-vod/smil:497115.smil/playlist.m3u8");
        let live = r#"var config = { targetId: 'p', rtvcplay: { isLive: true, channelId: 68 }, sources: { hls: [ { mimetype: 'application/x-mpegurl', url: 'https://s/live.m3u8' } ] } };"#;
        let cfg = player_config(live).unwrap();
        assert_eq!(jstr(&cfg, &["rtvcplay", "channelId"]).as_deref(), Some("68"));
        assert_eq!(player_formats(&cfg).len(), 1);
    }
}
