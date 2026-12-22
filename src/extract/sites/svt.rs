//! SVT Play (`svtplay.se/video/<id>/...`, `/klipp/<id>`, live `/kanaler/<channel>`, `svtbarn.se`), through SVT's
//! video player API: the HLS (CMAF) and DASH manifests and the WebVTT subtitles. Programmes cleared only for Sweden
//! answer GEO_BLOCKED from elsewhere.

use crate::extract::util::{date_from_unix, host, jnum, jstr, meta, path_parts, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle, Thumbnail};
use serde_json::Value;

/// The player API's id for `url` (`ch-<channel>` for live channels).
fn video_id(url: &str) -> Option<String> {
    let p = path_parts(url);
    let id = match host(url).as_str() {
        "svtplay.se" => match p.first().map(String::as_str) {
            Some("video" | "klipp") => p.get(1)?.clone(),
            Some("kanaler") => format!("ch-{}", p.get(1)?),
            _ => return None,
        },
        "svtbarn.se" if p.len() >= 3 => p[2].clone(),
        _ => return None,
    };
    (!id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')).then_some(id)
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// Formats from the API's `videoReferences`: one HLS and one DASH manifest (the `full` ones, with HEVC when there is
/// some, else the AVC ones), ranked HLS first; the low-bandwidth and HbbTV copies repeat the same renditions.
fn formats_from(info: &Value) -> Vec<Format> {
    let refs: Vec<(String, String)> = info["videoReferences"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| Some((jstr(r, &["format"]).or_else(|| jstr(r, &["playerType"])).unwrap_or_default(), jstr(r, &["url"])?)))
        .collect();
    let mut out: Vec<Format> = Vec::new();
    let pick = |names: &[&str]| names.iter().find_map(|n| refs.iter().find(|(k, _)| k == n)).cloned();
    let chosen: Vec<(String, String)> = match (pick(&["hls-cmaf-full", "hls-cmaf-avc", "hls"]), pick(&["dash-full", "dash-avc", "dash"])) {
        (None, None) => refs.iter().filter(|(k, _)| !k.contains("-lb") && !k.contains("hbbtv")).cloned().collect(),
        (h, d) => h.into_iter().chain(d).collect(),
    };
    for (kind, u) in chosen {
        if out.iter().any(|f| f.url == u) {
            continue;
        }
        let path = u.split('?').next().unwrap_or(&u);
        let mut f = if path.ends_with(".m3u8") {
            Format::hls(&kind, &u)
        } else if path.ends_with(".mpd") {
            let mut f = Format::dash(&kind, &u);
            f.preference = Some(-1);
            f
        } else if path.ends_with(".mp4") {
            Format::http(&kind, &u, "mp4")
        } else {
            continue;
        };
        f.language = Some("sv".into());
        out.push(f);
    }
    out
}

fn subtitles_from(info: &Value) -> std::collections::BTreeMap<String, Vec<Subtitle>> {
    let mut out: std::collections::BTreeMap<String, Vec<Subtitle>> = std::collections::BTreeMap::new();
    for s in info["subtitleReferences"].as_array().into_iter().flatten() {
        let Some(u) = jstr(s, &["url"]) else { continue };
        let lang = jstr(s, &["language"]).unwrap_or_else(|| "sv".into());
        // yt-dlp's fix: the "text-open" track only has the forced (foreign-language) lines.
        let lang = if u.contains("text-open") { format!("{lang}-forced") } else { lang };
        let ext = if u.ends_with(".vtt") || jstr(s, &["format"]).as_deref() == Some("webvtt") { "vtt" } else { "srt" };
        out.entry(lang).or_default().push(Subtitle { url: u, ext: ext.into(), name: jstr(s, &["label"]) });
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let info: Value = http.get_json(&format!("https://api.svt.se/videoplayer-api/video/{id}"), &[]).await?;
    let formats = formats_from(&info);
    let rights = &info["rights"];
    if formats.is_empty() {
        if rights["geoBlockedSweden"].as_bool() == Some(true) {
            return Err(ExtractError::new("GEO_BLOCKED", "SVT Play: this programme plays only in Sweden (try --proxy)"));
        }
        return Err(ExtractError::unavailable("SVT Play: no streams for this video"));
    }
    // A Sweden-only programme still lists its manifests; the CDN refuses them elsewhere.
    if rights["geoBlockedSweden"].as_bool() == Some(true) {
        if let Err(e) = http.get_text(&formats[0].url, &[]).await {
            if matches!(e.code, "HTTP_FORBIDDEN" | "GEO_BLOCKED") {
                return Err(ExtractError::new("GEO_BLOCKED", "SVT Play: this programme plays only in Sweden (try --proxy)"));
            }
        }
    }
    if rights["drmCopyProtection"].as_bool() == Some(true) {
        return Err(ExtractError::drm("SVT Play"));
    }
    // The page gives the title, description and picture the API lacks.
    let page = if url.contains("svtplay.se") { http.get_text(url, &[]).await.ok().map(|(_, h)| h) } else { None };
    let og = |k: &str| page.as_deref().and_then(|h| meta(h, &[k]));
    let series = jstr(&info, &["programTitle"]);
    let episode = jstr(&info, &["episodeTitle"]);
    let title = match (&series, &episode) {
        (Some(s), Some(e)) if s != e => format!("{s} - {e}"),
        _ => episode.clone().or(series.clone()).or_else(|| og("og:title").map(|t| t.split(" | ").next().unwrap_or(&t).to_string())).unwrap_or(id.clone()),
    };
    let ts = jstr(rights, &["validFrom"]).and_then(|s| unix_from_iso(&s));
    let thumb = og("og:image");
    let live = info["live"].as_bool().unwrap_or(false);
    Ok(Extracted::Video(Media {
        id: jstr(&info, &["svtId"]).unwrap_or(id.clone()),
        title,
        extractor: "svtplay".into(),
        webpage_url: url.to_string(),
        description: og("og:description"),
        channel: series,
        duration: jnum(&info, &["contentDuration"]).or_else(|| jnum(&info, &["materialLength"])),
        timestamp: if live { None } else { ts },
        upload_date: if live { None } else { ts.map(date_from_unix) },
        is_live: Some(live),
        age_limit: info["blockedForChildren"].as_bool().map(|b| if b { 18 } else { 0 }),
        thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), width: None, height: None }).collect(),
        thumbnail: thumb,
        subtitles: subtitles_from(&info),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_references() {
        assert_eq!(video_id("https://www.svtplay.se/video/8y22MvV/aktuellt/ikvall-21-00").as_deref(), Some("8y22MvV"));
        assert_eq!(video_id("https://www.svtplay.se/kanaler/svt1").as_deref(), Some("ch-svt1"));
        assert_eq!(video_id("https://www.svtplay.se/aktuellt"), None);
        let info = serde_json::json!({"videoReferences": [
            {"format": "dash-avc", "url": "https://x/dash-avc.mpd"}, {"format": "dash", "url": "https://x/dash-avc.mpd"},
            {"format": "hls-cmaf-lb-full", "url": "https://x/hls-cmaf-lb-full.m3u8"}, {"format": "hls-cmaf-full", "url": "https://x/hls-cmaf-full.m3u8"}],
            "subtitleReferences": [{"url": "https://x/text/text-open.vtt", "language": "sv", "format": "webvtt"}]});
        let f = formats_from(&info);
        assert_eq!(f.iter().map(|f| f.format_id.as_str()).collect::<Vec<_>>(), vec!["hls-cmaf-full", "dash-avc"]);
        assert!(subtitles_from(&info).contains_key("sv-forced"));
    }
}
