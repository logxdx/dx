//! SRG SSR Play (`srf.ch`, `rts.ch`, `rsi.ch`, `rtr.ch`, `play.swissinfo.ch`: `/play/tv|radio/<show>/video|audio/
//! <slug>?id=<id>` or `?urn=urn:<bu>:video:<id>`, the popup players, and `srgssr:<bu>:<type>:<id>`), through the
//! SRG integration layer's media composition: the HLS (and HTTP) resources, podcast files and subtitles. Media cleared
//! only for Switzerland answer GEO_BLOCKED from elsewhere.

use crate::extract::util::{date_from_unix, host, jnum, jstr, path_parts, query_param, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle, Thumbnail};
use serde_json::Value;
use std::collections::BTreeMap;

/// (business unit, media type, id).
fn ids(url: &str) -> Option<(String, String, String)> {
    let valid_id = |s: &str| (s.len() == 36 && s.chars().all(|c| c.is_ascii_hexdigit() || c == '-')) || (!s.is_empty() && s.chars().all(|c| c.is_ascii_digit()));
    let from_urn = |urn: &str| -> Option<(String, String, String)> {
        // `srgssr:srf:video:<id>`, `urn:srf:video:<id>`, `urn:srf:scc:video:<id>`.
        let parts: Vec<&str> = urn.split(':').collect();
        let (bu, ty, id) = match parts.as_slice() {
            [_, bu, ty, id] => (bu, ty, id),
            [_, bu, _, ty, id] => (bu, ty, id),
            _ => return None,
        };
        (matches!(*bu, "srf" | "rts" | "rsi" | "rtr" | "swi") && matches!(*ty, "video" | "audio") && valid_id(id)).then(|| (bu.to_string(), ty.to_string(), id.to_string()))
    };
    if url.starts_with("srgssr:") {
        return from_urn(url);
    }
    let h = host(url);
    if h == "tp.srgssr.ch" {
        return from_urn(&query_param(url, "urn")?);
    }
    let bu = match h.strip_prefix("play.").unwrap_or(&h) {
        "srf.ch" => "srf",
        "rts.ch" => "rts",
        "rsi.ch" => "rsi",
        "rtr.ch" => "rtr",
        "swissinfo.ch" => "swi",
        _ => return None,
    };
    let p = path_parts(url);
    if p.first().map(String::as_str) != Some("play") || !matches!(p.get(1).map(String::as_str), Some("tv" | "radio")) {
        return None;
    }
    let ty = match (p.get(2).map(String::as_str), p.get(3).map(String::as_str)) {
        (Some("popupvideoplayer"), _) => "video",
        (Some("popupaudioplayer"), _) => "audio",
        (Some(_), Some(t @ ("video" | "audio"))) if p.len() >= 5 => t,
        _ => return None,
    };
    if let Some(urn) = query_param(url, "urn") {
        let (_, _, id) = from_urn(&urn)?;
        return Some((bu.into(), ty.into(), id));
    }
    let id = query_param(url, "id").filter(|i| valid_id(i))?;
    Some((bu.into(), ty.into(), id))
}

pub fn matches(url: &str) -> bool {
    ids(url).is_some()
}

fn default_lang(bu: &str) -> &'static str {
    match bu {
        "srf" => "de",
        "rts" => "fr",
        "rsi" => "it",
        "rtr" => "rm",
        _ => "en",
    }
}

fn block_message(reason: &str) -> Option<&'static str> {
    Some(match reason {
        "AGERATING12" => "To protect children under the age of 12, this video is only available between 8 p.m. and 6 a.m.",
        "AGERATING18" => "To protect children under the age of 18, this video is only available between 11 p.m. and 5 a.m.",
        "LEGAL" => "The video cannot be transmitted for legal reasons.",
        "STARTDATE" => "This video is not yet available. Please try again later.",
        "ENDDATE" => "For legal reasons, this video was only available for a specified period of time.",
        _ => return None,
    })
}

/// Formats and subtitles of one chapter of the media composition. Returns whether a resource needed DRM.
fn formats_from(chapter: &Value, bu: &str, media_type: &str) -> (Vec<Format>, BTreeMap<String, Vec<Subtitle>>, bool) {
    let mut formats: Vec<Format> = Vec::new();
    let mut drm = false;
    for r in chapter["resourceList"].as_array().into_iter().flatten() {
        let Some(u) = jstr(r, &["url"]).filter(|u| u.starts_with("http")) else { continue };
        if r["drmList"].as_array().is_some_and(|d| !d.is_empty()) {
            drm = true;
            continue;
        }
        let protocol = jstr(r, &["protocol"]).unwrap_or_default();
        let quality = jstr(r, &["quality"]).unwrap_or_default();
        let fid = [Some(protocol.clone()), jstr(r, &["encoding"]), Some(quality.clone())].into_iter().flatten().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("-");
        if formats.iter().any(|f| f.url == u) {
            continue;
        }
        let mut f = match protocol.as_str() {
            "HLS" => Format::hls(&fid, &u),
            "HTTP" | "HTTPS" => Format::http(&fid, &u, crate::extract::util::url_ext(&u).as_deref().unwrap_or("mp4")),
            _ => continue,
        };
        f.preference = Some(if quality == "HD" { 1 } else { 0 });
        if media_type == "audio" {
            f = f.audio_only(jstr(r, &["audioCodec"]).map(|c| c.to_ascii_lowercase()).as_deref().unwrap_or("aac"));
        }
        formats.push(f);
    }
    if jnum(chapter, &["position"]) == Some(0.0) {
        for (p, q) in [("S", "SD"), ("H", "HD")] {
            if let Some(u) = jstr(chapter, &[&format!("podcast{p}dUrl")]) {
                let ext = crate::extract::util::url_ext(&u).unwrap_or_else(|| "mp4".into());
                let mut f = Format::http(&format!("PODCAST-{q}"), &u, &ext);
                f.preference = Some(if q == "HD" { 1 } else { 0 });
                if media_type == "audio" || ext == "mp3" {
                    f = f.audio_only(if ext == "mp3" { "mp3" } else { "aac" });
                }
                formats.push(f);
            }
        }
    }
    let mut subs: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    if media_type == "video" {
        for s in chapter["subtitleList"].as_array().into_iter().flatten() {
            let Some(u) = jstr(s, &["url"]) else { continue };
            let lang = jstr(s, &["locale"]).unwrap_or_else(|| default_lang(bu).into());
            let ext = jstr(s, &["format"]).map(|f| f.to_ascii_lowercase()).unwrap_or_else(|| "vtt".into());
            let ext = if ext == "webvtt" { "vtt".to_string() } else { ext };
            subs.entry(lang).or_default().push(Subtitle { url: u, ext, name: None });
        }
    }
    (formats, subs, drm)
}

/// Adds the Akamai token SRG's older streams need (`tokenType: AKAMAI`).
async fn tokenize(http: &Http, u: &str) -> String {
    let token = http.get_json("https://tp.srgssr.ch/akahd/token?acl=*", &[]).await.ok();
    match token.as_ref().and_then(|t| jstr(t, &["token", "authparams"])) {
        Some(a) => format!("{u}{}{a}", if u.contains('?') { '&' } else { '?' }),
        None => u.to_string(),
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (bu, media_type, id) = ids(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let q = if media_type == "video" { "?onlyChapters=true" } else { "" };
    let comp = http.get_json(&format!("https://il.srgssr.ch/integrationlayer/2.0/{bu}/mediaComposition/{media_type}/{id}.json{q}"), &[]).await?;
    let chapter = comp["chapterList"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|c| jstr(c, &["id"]).as_deref() == Some(id.as_str()))
        .ok_or_else(|| ExtractError::unavailable("SRG SSR: no media information found"))?;
    if let Some(reason) = jstr(chapter, &["blockReason"]) {
        if reason == "GEOBLOCK" {
            return Err(ExtractError::new("GEO_BLOCKED", "SRG SSR: for legal reasons, this media is only available in Switzerland (try --proxy)"));
        }
        if let Some(msg) = block_message(&reason) {
            return Err(ExtractError::unavailable(format!("SRG SSR: {msg}")));
        }
    }
    let (mut formats, subtitles, drm) = formats_from(chapter, &bu, &media_type);
    for r in chapter["resourceList"].as_array().into_iter().flatten() {
        if jstr(r, &["tokenType"]).as_deref() == Some("AKAMAI") {
            if let Some(u) = jstr(r, &["url"]) {
                if let Some(f) = formats.iter_mut().find(|f| f.url == u) {
                    f.url = tokenize(http, &u).await;
                }
            }
        }
    }
    if formats.is_empty() {
        return Err(if drm { ExtractError::drm("SRG SSR") } else { ExtractError::unavailable("SRG SSR: no streams for this media") });
    }
    // `playableAbroad: false`: the CDN refuses the playlists outside Switzerland.
    if chapter["playableAbroad"].as_bool() == Some(false) {
        if let Some(f) = formats.iter().find(|f| f.protocol == crate::extract::Protocol::M3u8) {
            if let Err(e) = http.get_text(&f.url, &[]).await {
                if matches!(e.code, "HTTP_FORBIDDEN" | "GEO_BLOCKED") {
                    return Err(ExtractError::new("GEO_BLOCKED", "SRG SSR: this media is only available in Switzerland (try --proxy)"));
                }
            }
        }
    }
    let ts = jstr(chapter, &["date"]).and_then(|d| unix_from_iso(&d));
    let thumb = jstr(chapter, &["imageUrl"]);
    Ok(Extracted::Video(Media {
        id,
        title: jstr(chapter, &["title"]).unwrap_or_default(),
        extractor: "SRGSSR".into(),
        webpage_url: url.to_string(),
        description: jstr(chapter, &["description"]),
        channel: jstr(&comp, &["show", "title"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jnum(chapter, &["duration"]).map(|ms| ms / 1000.0),
        thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), width: None, height: None }).collect(),
        thumbnail: thumb,
        formats,
        subtitles,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_resources() {
        let t = |u: &str| ids(u).map(|(b, t, i)| format!("{b}:{t}:{i}"));
        assert_eq!(
            t("http://www.srf.ch/play/tv/10vor10/video/snowden-beantragt-asyl-in-russland?id=28e1a57d-5b76-4399-8ab3-9097f071e6c5").as_deref(),
            Some("srf:video:28e1a57d-5b76-4399-8ab3-9097f071e6c5")
        );
        assert_eq!(t("http://www.rts.ch/play/tv/-/video/le-19h30?id=6348260").as_deref(), Some("rts:video:6348260"));
        assert_eq!(t("https://www.rts.ch/play/tv/19h30/video/le-19h30?urn=urn:rts:video:6348260").as_deref(), Some("rts:video:6348260"));
        assert_eq!(t("http://play.swissinfo.ch/play/tv/business/video/why-people-were-against-tax-reforms?id=42960270").as_deref(), Some("swi:video:42960270"));
        assert_eq!(t("https://www.srf.ch/play/radio/popupaudioplayer?id=50b20dc8-f05b-4972-bf03-e438ff2833eb").as_deref(), Some("srf:audio:50b20dc8-f05b-4972-bf03-e438ff2833eb"));
        assert_eq!(t("srgssr:rts:video:6348260").as_deref(), Some("rts:video:6348260"));
        assert_eq!(t("https://tp.srgssr.ch/p/rts/default?urn=urn:rts:video:6348260").as_deref(), Some("rts:video:6348260"));
        assert!(t("https://www.srf.ch/play/tv/sendung/10vor10?id=c38cc259").is_none());
        let c = serde_json::json!({"position": 0, "podcastSdUrl": "https://x/p.mp3", "resourceList": [
            {"protocol": "HLS", "quality": "HD", "encoding": "H264", "url": "https://x/master.m3u8"},
            {"protocol": "DASH", "quality": "HD", "url": "https://x/a.mpd", "drmList": [{"type": "WIDEVINE"}]}],
            "subtitleList": [{"url": "https://x/s.vtt", "format": "VTT"}]});
        let (f, s, drm) = formats_from(&c, "srf", "video");
        assert_eq!(f.iter().map(|f| f.format_id.as_str()).collect::<Vec<_>>(), vec!["HLS-H264-HD", "PODCAST-SD"]);
        assert!(drm);
        assert_eq!(s["de"][0].ext, "vtt");
    }
}
