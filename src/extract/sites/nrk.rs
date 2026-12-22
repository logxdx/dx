//! NRK TV and NRK Radio (`tv.nrk.no/.../<PRF-id>`, `radio.nrk.no/...`, `tv.nrksuper.no/...`, `nrk.no/video/PS*<id>`,
//! live `tv.nrk.no/direkte/<channel>`), through NRK's playback API (`psapi.nrk.no`): the HLS manifest (all
//! renditions, not the adaptive subset the player asks for), MP3 for radio, and the WebVTT subtitles. Programmes NRK
//! may only show in Norway answer GEO_BLOCKED from elsewhere; encrypted assets are skipped (DRM_PROTECTED when that is
//! all there is).

use crate::extract::util::{date_from_unix, host, jstr, parse_duration, path_parts, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle, Thumbnail};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

const ACCEPT: &str = "application/vnd.nrk.psapi+json; version=9; player=tv-player; device=player-core";

/// (id, is a live channel).
fn ids(url: &str) -> Option<(String, bool)> {
    static EP: OnceLock<Regex> = OnceLock::new();
    let ep = EP.get_or_init(|| Regex::new(r"^[a-zA-Z]{4}\d{8}$").unwrap());
    let h = host(url);
    let p = path_parts(url);
    match h.as_str() {
        "tv.nrk.no" | "radio.nrk.no" | "tv.nrksuper.no" | "nrksuper.no" => {
            if p.first().map(String::as_str) == Some("direkte") {
                return p.get(1).map(|c| (c.clone(), true));
            }
            p.iter().rev().find(|s| ep.is_match(s)).map(|s| (s.to_ascii_uppercase(), false))
        }
        "nrk.no" if p.first().map(String::as_str) == Some("video") => {
            let last = p.get(1)?;
            let id = last.strip_prefix("PS*").or_else(|| last.split_once('_').map(|(_, b)| b)).unwrap_or(last);
            (!id.is_empty()).then(|| (id.to_string(), false))
        }
        "psapi.nrk.no" | "v8-psapi.nrk.no" | "v8.psapi.nrk.no" if p.first().map(String::as_str) == Some("mediaelement") => {
            p.get(1).map(|i| (i.clone(), false))
        }
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    ids(url).is_some()
}

/// The asset URL asking for every rendition: no `adap` subset, no bandwidth caps, subtitles off (`s=0`).
fn full_ladder(asset: &str) -> String {
    let Ok(mut u) = url::Url::parse(asset) else { return asset.to_string() };
    let keep: Vec<(String, String)> = u
        .query_pairs()
        .filter(|(k, _)| !matches!(k.as_ref(), "adap" | "bw_low" | "bw_high" | "no_audio_only" | "s"))
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    u.query_pairs_mut().clear().extend_pairs(keep).append_pair("s", "0");
    u.to_string()
}

fn formats_from(playable: &Value) -> (Vec<Format>, bool) {
    let mut out = Vec::new();
    let mut encrypted = false;
    for a in playable["assets"].as_array().into_iter().flatten() {
        let Some(u) = jstr(a, &["url"]) else { continue };
        if a["encrypted"].as_bool() == Some(true) {
            encrypted = true;
            continue;
        }
        let fmt = jstr(a, &["format"]).unwrap_or_default().to_ascii_lowercase();
        if fmt == "hls" || u.split('?').next().unwrap_or("").ends_with(".m3u8") {
            out.push(Format::hls("hls", &full_ladder(&u)));
        } else if fmt == "mp3" {
            out.push(Format::http("mp3", &u, "mp3").audio_only("mp3"));
        }
    }
    (out, encrypted)
}

async fn api(http: &Http, item: &str, id: &str, live: bool) -> Result<Value> {
    let kind = if live { "channel" } else { "program" };
    match http.get_json(&format!("https://psapi.nrk.no/playback/{item}/{kind}/{id}"), &[("Accept", ACCEPT)]).await {
        Ok(v) => Ok(v),
        Err(e) if e.code == "HTTP_STATUS" => http.get_json(&format!("https://psapi.nrk.no/playback/{item}/{id}"), &[("Accept", ACCEPT)]).await,
        Err(e) => Err(e),
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (id, live) = ids(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let manifest = api(http, "manifest", &id, live).await?;
    if jstr(&manifest, &["playability"]).as_deref() == Some("nonPlayable") {
        let np = &manifest["nonPlayable"];
        let kind = jstr(np, &["messageType"]).unwrap_or_default();
        if kind.to_ascii_lowercase().contains("isgeoblocked") || np["usageRights"]["isGeoBlocked"].as_bool() == Some(true) {
            return Err(ExtractError::new("GEO_BLOCKED", "NRK: this programme plays only in Norway (try --proxy)"));
        }
        let msg = jstr(np, &["endUserMessage"]).unwrap_or(kind);
        return Err(ExtractError::unavailable(format!("NRK: {msg}")));
    }
    let playable = &manifest["playable"];
    let (formats, encrypted) = formats_from(playable);
    if formats.is_empty() {
        return Err(if encrypted { ExtractError::drm("NRK") } else { ExtractError::unavailable("NRK: no streams for this programme") });
    }
    let id = jstr(&manifest, &["id"]).unwrap_or(id);
    let meta = api(http, "metadata", &id, live).await.unwrap_or(Value::Null);
    let pre = &meta["preplay"];
    let mut title = jstr(pre, &["titles", "title"]).unwrap_or(id.clone());
    if let Some(sub) = jstr(pre, &["titles", "subtitle"]) {
        title = format!("{title} - {sub}");
    }
    let mut subtitles: std::collections::BTreeMap<String, Vec<Subtitle>> = std::collections::BTreeMap::new();
    for s in playable["subtitles"].as_array().into_iter().flatten() {
        let Some(u) = jstr(s, &["webVtt"]) else { continue };
        let mut key = jstr(s, &["language"]).unwrap_or_else(|| "nb".into());
        if let Some(t) = jstr(s, &["type"]) {
            key = format!("{key}-{t}");
        }
        subtitles.entry(key).or_default().push(Subtitle { url: u, ext: "vtt".into(), name: jstr(s, &["label"]) });
    }
    let thumbnails: Vec<Thumbnail> = pre["poster"]["images"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| {
            Some(Thumbnail {
                url: jstr(i, &["url"])?,
                width: i["pixelWidth"].as_u64().map(|n| n as u32),
                height: i["pixelHeight"].as_u64().map(|n| n as u32),
            })
        })
        .collect();
    let age = match jstr(&meta, &["legalAge", "body", "rating", "code"]).as_deref() {
        Some("A") => Some(0),
        Some(c) => c.parse().ok(),
        None => None,
    };
    let ts = jstr(&manifest, &["availability", "onDemand", "from"]).and_then(|s| unix_from_iso(&s));
    let duration = jstr(playable, &["duration"]).or_else(|| jstr(&meta, &["duration"])).and_then(|d| parse_duration(&d));
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title,
        extractor: "nrk".into(),
        webpage_url: url.to_string(),
        description: jstr(pre, &["description"]).map(|d| d.replace('\r', "\n")),
        duration,
        timestamp: if live { None } else { ts },
        upload_date: if live { None } else { ts.map(date_from_unix) },
        is_live: Some(live),
        age_limit: age,
        thumbnail: thumbnails.last().map(|t| t.url.clone()),
        thumbnails,
        subtitles,
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_ladder() {
        assert_eq!(ids("https://tv.nrk.no/program/MDDP12000117"), Some(("MDDP12000117".into(), false)));
        assert_eq!(ids("https://tv.nrk.no/serie/the-summer/sesong/1/episode/KMNO10070626"), Some(("KMNO10070626".into(), false)));
        assert_eq!(ids("https://tv.nrk.no/direkte/nrk1"), Some(("nrk1".into(), true)));
        assert_eq!(ids("https://www.nrk.no/video/PS*150533"), Some(("150533".into(), false)));
        assert_eq!(ids("https://tv.nrk.no/"), None);
        assert_eq!(
            full_ladder("https://nrk-od-world-67.akamaized.net/open/ps/x/a.smil/cmaf.m3u8?adap=large_h265&bw_low=10"),
            "https://nrk-od-world-67.akamaized.net/open/ps/x/a.smil/cmaf.m3u8?s=0"
        );
    }
}
