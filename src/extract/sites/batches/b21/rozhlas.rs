//! Czech Radio (Český rozhlas): an old player page (`prehravac.rozhlas.cz/audio/<id>`), a station article with its
//! player (`<station>.rozhlas.cz/<slug>-<id>`, `english.radio.cz/...`) and mujRozhlas episodes, serials and shows
//! (`mujrozhlas.cz/<show>/<episode>`) through the mujRozhlas API.
//!
//! An article's recordings are playlist entries `<page>#dx-item=<id>`, read back from the page.

use super::common::{item_link, search, split_item};
use crate::extract::util::{date_from_unix, html_unescape, jnum, jstr, meta, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;

#[derive(Debug, PartialEq)]
enum Kind {
    Player(String),
    Vltava(String),
    Muj(String),
}

fn kind(url: &str) -> Option<Kind> {
    let url = url.split('#').next().unwrap_or(url);
    if let Some(c) = crate::extract::util::regex_cached(r"^https?://(?:www\.)?prehravac\.rozhlas\.cz/audio/([0-9]+)").ok()?.captures(url) {
        return Some(Kind::Player(c[1].to_string()));
    }
    if let Some(c) = crate::extract::util::regex_cached(r"^https?://(?:\w+\.rozhlas|english\.radio)\.cz/[\w-]+-(\d+)").ok()?.captures(url) {
        return Some(Kind::Vltava(c[1].to_string()));
    }
    let c = crate::extract::util::regex_cached(r"^https?://(?:www\.)?mujrozhlas\.cz/(?:[^/]+/)*([^/?#&]+)").ok()?.captures(url)?;
    Some(Kind::Muj(c[1].to_string()))
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// Formats of an entry's `audioLinks`.
fn formats(entry: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    for a in entry["audioLinks"].as_array().into_iter().flatten() {
        let Some(u) = jstr(a, &["url"]).filter(|u| u.starts_with("http")) else { continue };
        let v = jstr(a, &["variant"]).unwrap_or_else(|| "mp3".into());
        let f = match v.as_str() {
            "dash" => Format::dash("dash", &u),
            "hls" => {
                let mut f = Format::hls("hls", &u);
                f.ext = "m4a".into();
                f
            }
            _ => {
                let mut f = Format::http(&v, &u, &v).audio_only(&v);
                f.abr = jnum(a, &["bitrate"]);
                f.filesize = jnum(a, &["sizeInBytes"]).map(|n| n as u64);
                f
            }
        };
        out.push(f);
    }
    super::common::unique_ids(&mut out);
    out
}

fn vltava_media(e: &Value, page: &str) -> Option<Media> {
    let id = jstr(e, &["meta", "ga", "contentId"])?;
    let ts = jstr(e, &["since"]).and_then(|s| unix_from_iso(&s));
    Some(Media {
        title: jstr(e, &["meta", "ga", "contentName"]).unwrap_or_else(|| id.clone()),
        id,
        extractor: "RozhlasVltava".into(),
        webpage_url: page.into(),
        description: jstr(e, &["title"]),
        duration: jnum(e, &["duration"]),
        uploader: jstr(e, &["meta", "ga", "contentAuthor"]),
        channel_id: jstr(e, &["meta", "ga", "contentCreator"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        formats: formats(e),
        ..Default::default()
    })
}

fn muj_media(e: &Value) -> Option<Media> {
    let id = jstr(e, &["meta", "ga", "contentId"])?;
    let a = &e["attributes"];
    let ts = jstr(a, &["since"]).and_then(|s| unix_from_iso(&s));
    Some(Media {
        title: jstr(a, &["title"]).unwrap_or_else(|| id.clone()),
        webpage_url: jstr(e, &["id"]).map(|u| format!("https://www.mujrozhlas.cz/episode/{u}")).unwrap_or_default(),
        id,
        extractor: "MujRozhlas".into(),
        description: jstr(a, &["description"]),
        uploader: jstr(e, &["meta", "ga", "contentAuthor"]),
        channel: jstr(a, &["mirroredShow", "title"]),
        channel_id: jstr(e, &["meta", "ga", "contentCreator"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnail: jstr(a, &["asset", "url"]).filter(|u| u.starts_with("http")),
        duration: jnum(a, &["duration"]),
        formats: formats(a),
        ..Default::default()
    })
}

async fn api(http: &Http, path: &str, id: &str) -> Result<Value> {
    let d = http.get_json(&format!("https://api.mujrozhlas.cz/{path}/{id}"), &[]).await?;
    Ok(d["data"].clone())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (page_url, item) = split_item(url);
    match kind(&page_url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Player(id) => {
            let (_, page) = http.get_text(&format!("https://prehravac.rozhlas.cz/audio/{id}"), &[]).await?;
            let title = search(&page, &[r#"(?s)<h3>(.+?)</h3>\s*<p[^>]*>.*?</p>\s*<div[^>]+id=["']player-track"#])
                .map(|t| super::common::clean(&t).unwrap_or(t))
                .or_else(|| meta(&page, &["og:title"]).map(|t| t.strip_prefix("Radio Wave - ").unwrap_or(&t).to_string()))
                .unwrap_or_else(|| id.clone());
            let description = search(&page, &[r#"(?s)<p[^>]+title="([^"]+)"[^>]*>.*?</p>\s*<div[^>]+id=["']player-track"#]).map(|d| html_unescape(&d));
            Ok(Extracted::Video(Media {
                formats: vec![Format::http("mp3", &format!("http://media.rozhlas.cz/_audio/{id}.mp3"), "mp3").audio_only("mp3")],
                id,
                title,
                extractor: "Rozhlas".into(),
                webpage_url: page_url,
                description,
                duration: search(&page, &[r#"data-duration=["'](\d+)"#]).and_then(|d| d.parse().ok()),
                ..Default::default()
            }))
        }
        Kind::Vltava(id) => {
            let (_, page) = http.get_text(&page_url, &[]).await?;
            let raw = search(&page, &[r#"<div class="mujRozhlasPlayer" data-player='([^']+)'>"#]).ok_or_else(|| ExtractError::unavailable("Czech Radio: no player on this page"))?;
            let d: Value = serde_json::from_str(&html_unescape(&raw)).map_err(|_| ExtractError::parse("Czech Radio: bad player data"))?;
            let data = &d["data"];
            let list: Vec<&Value> = data["playlist"].as_array().into_iter().flatten().collect();
            if let Some(item) = item {
                let e = list.iter().find(|e| jstr(e, &["meta", "ga", "contentId"]).as_deref() == Some(item.as_str())).ok_or_else(|| ExtractError::unavailable("Czech Radio: recording not on this page"))?;
                let m = vltava_media(e, &page_url).ok_or_else(|| ExtractError::unavailable("Czech Radio: no audio"))?;
                if m.formats.is_empty() {
                    return Err(ExtractError::unavailable("Czech Radio: this recording is no longer available"));
                }
                return Ok(Extracted::Video(m));
            }
            Ok(Extracted::Playlist(Playlist {
                id: jstr(data, &["embedId"]).unwrap_or(id),
                title: jstr(data, &["series", "title"]).or_else(|| meta(&page, &["og:title"])).unwrap_or_default(),
                extractor: "RozhlasVltava".into(),
                webpage_url: page_url.clone(),
                uploader: None,
                entries: list
                    .iter()
                    .filter_map(|e| {
                        let cid = jstr(e, &["meta", "ga", "contentId"])?;
                        Some(Entry {
                            url: item_link(&page_url, &cid),
                            id: Some(cid),
                            title: jstr(e, &["meta", "ga", "contentName"]),
                            duration: jnum(e, &["duration"]),
                            uploader: None,
                        })
                    })
                    .collect(),
            }))
        }
        Kind::Muj(slug) => {
            // `mujrozhlas.cz/episode/<uuid>`: a show's entry, read from the API alone.
            if crate::extract::util::path_parts(&page_url).first().map(String::as_str) == Some("episode") && slug.len() == 36 {
                let e = api(http, "episodes", &slug).await?;
                let m = muj_media(&e).ok_or_else(|| ExtractError::unavailable("mujRozhlas: episode not found"))?;
                if m.formats.is_empty() {
                    return Err(ExtractError::unavailable("mujRozhlas: this episode is no longer available"));
                }
                return Ok(Extracted::Video(m));
            }
            let (_, page) = http.get_text(&page_url, &[]).await?;
            let info = crate::extract::util::json_after_re(&page, &crate::extract::util::regex_cached(r"\bvar\s+dl\s*=").unwrap()).ok_or_else(|| ExtractError::parse("mujRozhlas: no page data"))?;
            let entity = jstr(&info, &["siteEntityBundle"]).unwrap_or_default();
            match entity.as_str() {
                "episode" | "serialPart" => {
                    let cid = jstr(&info, &["contentId"]).ok_or_else(|| ExtractError::parse("mujRozhlas: no content id"))?;
                    let e = api(http, "episodes", &cid).await?;
                    let mut m = muj_media(&e).ok_or_else(|| ExtractError::unavailable("mujRozhlas: episode not found"))?;
                    m.webpage_url = page_url;
                    if m.formats.is_empty() {
                        return Err(ExtractError::unavailable("mujRozhlas: this episode is no longer available"));
                    }
                    Ok(Extracted::Video(m))
                }
                "show" | "serial" => {
                    let pid = if entity == "show" {
                        jstr(&info, &["contentShow"]).map(|s| s.split(':').next().unwrap_or("").to_string())
                    } else {
                        jstr(&info, &["contentId"])
                    }
                    .ok_or_else(|| ExtractError::parse("mujRozhlas: no show id"))?;
                    let data = api(http, &format!("{entity}s"), &pid).await?;
                    let mut next = jstr(&data, &["relationships", "episodes", "links", "related"]);
                    let mut entries = Vec::new();
                    for _ in 0..500 {
                        let Some(u) = next.take() else { break };
                        let Ok(eps) = http.get_json(&u, &[]).await else { break };
                        for e in eps["data"].as_array().into_iter().flatten() {
                            let (Some(eid), Some(_)) = (jstr(e, &["id"]), jstr(e, &["meta", "ga", "contentId"])) else { continue };
                            entries.push(Entry {
                                url: format!("https://www.mujrozhlas.cz/episode/{eid}"),
                                id: Some(eid),
                                title: jstr(e, &["attributes", "title"]),
                                duration: jnum(e, &["attributes", "duration"]),
                                uploader: None,
                            });
                        }
                        next = jstr(&eps, &["links", "next"]).filter(|u| u.starts_with("http"));
                    }
                    Ok(Extracted::Playlist(Playlist {
                        id: pid,
                        title: jstr(&data, &["attributes", "title"]).unwrap_or(slug),
                        extractor: "MujRozhlas".into(),
                        webpage_url: page_url,
                        uploader: None,
                        entries,
                    }))
                }
                other => Err(ExtractError::unavailable(format!("mujRozhlas: unsupported page type {other:?}"))),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(kind("http://prehravac.rozhlas.cz/audio/3421320/embed"), Some(Kind::Player("3421320".into())));
        assert_eq!(kind("https://wave.rozhlas.cz/papej-masicko-porcujeme-8891337"), Some(Kind::Vltava("8891337".into())));
        assert_eq!(kind("https://dvojka.rozhlas.cz/karel-siktanc-cerny-jezdec-8946969"), Some(Kind::Vltava("8946969".into())));
        assert_eq!(kind("https://www.mujrozhlas.cz/vykopavky/ach-jo-zase-teleci-rizek"), Some(Kind::Muj("ach-jo-zase-teleci-rizek".into())));
        assert_eq!(kind("https://www.mujrozhlas.cz/nespavci"), Some(Kind::Muj("nespavci".into())));
        assert!(!matches("https://www.rozhlas.cz/"));
    }

    #[test]
    fn audio_links() {
        let e = serde_json::json!({"audioLinks": [{"variant": "mp3", "bitrate": 128, "url": "https://a/b.mp3"}, {"variant": "hls", "url": "https://a/c.m3u8"}]});
        let f = formats(&e);
        assert_eq!(f.len(), 2);
        assert_eq!(f[0].abr, Some(128.0));
        assert!(f[0].is_audio_only());
        assert_eq!(f[1].ext, "m4a");
    }
}
