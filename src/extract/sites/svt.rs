//! SVT Play (`svtplay.se/video/<id>/...`, `/klipp/<id>`, live `/kanaler/<channel>`, `svtbarn.se`), through SVT's
//! video player API: the HLS (CMAF) and DASH manifests and the WebVTT subtitles. Programmes cleared only for Sweden
//! answer GEO_BLOCKED from elsewhere.
//!
//! Also SVT Play show pages (`svtplay.se/<show>[?tab=<season>]`, through SVT's content GraphQL API) and `svt.se`
//! news pages (the videos named in the page's URQL data) as playlists of those videos.

use crate::extract::util::{date_from_unix, find_values, host, jnum, jstr, json_after, meta, path_parts, query_param, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle, Thumbnail};
use serde_json::Value;

/// A show page on SVT Play: (slug, season tab).
fn series(url: &str) -> Option<(String, Option<String>)> {
    if host(url) != "svtplay.se" || video_id(url).is_some() {
        return None;
    }
    let p = path_parts(url);
    let [slug] = p.as_slice() else { return None };
    const NAV: &[&str] = &["sok", "kategori", "kanaler", "program", "genre", "mitt-svt-play", "barn", "nyheter", "sport", "start", "tv-tabla"];
    (!NAV.contains(&slug.as_str()) && slug.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        .then(|| (slug.clone(), query_param(url, "tab").filter(|t| !t.is_empty())))
}

/// An `svt.se` page (news, sport) whose videos are listed.
fn svt_page(url: &str) -> Option<String> {
    if host(url) != "svt.se" {
        return None;
    }
    path_parts(url).pop().filter(|s| !s.is_empty())
}

async fn extract_series(http: &Http, url: &str, slug: &str, season: Option<&str>) -> Result<Extracted> {
    let query = format!(
        "{{ listablesBySlug(slugs: [\"{slug}\"]) {{ associatedContent(include: [productionPeriod, season]) {{ items {{ item {{ ... on Episode {{ videoSvtId name }} }} }} id name }} id longDescription name shortDescription }} }}"
    );
    let v = http.get_json(&format!("https://api.svt.se/contento/graphql?query={}", crate::extract::util::enc(&query)), &[]).await?;
    let s = v["data"]["listablesBySlug"].get(0).cloned().ok_or_else(|| ExtractError::unavailable("SVT Play: show not found"))?;
    let (entries, season_name) = series_entries(&s, season);
    if entries.is_empty() {
        return Err(ExtractError::unavailable("SVT Play: no episodes online for this show"));
    }
    let name = jstr(&s, &["name"]);
    let title = match (name, season_name.or(season.map(str::to_string))) {
        (Some(n), Some(sn)) => format!("{n} - {sn}"),
        (Some(n), None) => n,
        (None, sn) => sn.unwrap_or_else(|| slug.to_string()),
    };
    Ok(Extracted::Playlist(Playlist {
        id: season.map(str::to_string).or_else(|| jstr(&s, &["id"])).unwrap_or_else(|| slug.to_string()),
        title,
        extractor: "svt:play:series".into(),
        webpage_url: url.to_string(),
        entries,
        ..Default::default()
    }))
}

/// The episodes of a show (or of one season of it) and the season's name.
fn series_entries(s: &Value, season: Option<&str>) -> (Vec<Entry>, Option<String>) {
    let mut entries = Vec::new();
    let mut season_name = None;
    for c in s["associatedContent"].as_array().into_iter().flatten() {
        if let Some(want) = season {
            if jstr(c, &["id"]).as_deref() != Some(want) {
                continue;
            }
            season_name = jstr(c, &["name"]);
        }
        for it in c["items"].as_array().into_iter().flatten() {
            let Some(id) = jstr(it, &["item", "videoSvtId"]) else { continue };
            entries.push(Entry { url: format!("https://www.svtplay.se/video/{id}"), title: jstr(it, &["item", "name"]), id: Some(id), ..Default::default() });
        }
    }
    (entries, season_name)
}

/// The video ids an `svt.se` page names in its URQL data (`window.__URQL_DATA__` or the older `urqlState`).
fn page_video_ids(html: &str) -> Vec<String> {
    let state = json_after(html, "__URQL_DATA__ =").or_else(|| json_after(html, "urqlState =")).or_else(|| json_after(html, "urqlState\":"));
    let mut out: Vec<String> = Vec::new();
    for entry in state.iter().filter_map(|s| s.as_object()).flat_map(|m| m.values()) {
        let Some(data) = entry["data"].as_str().and_then(|d| serde_json::from_str::<Value>(d).ok()) else { continue };
        // The page's main video first, then the others in the body.
        let mut found = vec![&data["page"]["topMedia"]["svtId"]];
        find_values(&data["page"], "svtId", &mut found);
        for v in found {
            if let Some(id) = v.as_str().filter(|i| !i.is_empty()) {
                if !out.iter().any(|o| o == id) {
                    out.push(id.to_string());
                }
            }
        }
    }
    out
}

async fn extract_svt_page(http: &Http, url: &str, display_id: &str) -> Result<Extracted> {
    let (_, html) = http.get_text(url, &[]).await?;
    let ids = page_video_ids(&html);
    let title = meta(&html, &["og:title"]);
    match ids.as_slice() {
        [] => Err(ExtractError::unavailable("SVT: no video on this page")),
        [one] => {
            let mut r = extract_id(http, url, one, false).await?;
            if let (Extracted::Video(m), Some(t)) = (&mut r, &title) {
                m.title = t.clone();
            }
            Ok(r)
        }
        many => Ok(Extracted::Playlist(Playlist {
            id: display_id.to_string(),
            title: title.unwrap_or_else(|| display_id.to_string()),
            extractor: "svt:page".into(),
            webpage_url: url.to_string(),
            entries: many.iter().map(|i| Entry { url: format!("https://www.svtplay.se/video/{i}"), id: Some(i.clone()), ..Default::default() }).collect(),
            ..Default::default()
        })),
    }
}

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
    video_id(url).is_some() || series(url).is_some() || svt_page(url).is_some()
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
    if let Some(id) = video_id(url) {
        return extract_id(http, url, &id, true).await;
    }
    if let Some((slug, season)) = series(url) {
        return extract_series(http, url, &slug, season.as_deref()).await;
    }
    let display_id = svt_page(url).ok_or_else(|| ExtractError::unsupported(url))?;
    extract_svt_page(http, url, &display_id).await
}

/// The video `id` of the player API; `read_page`: also read `url` (an SVT Play page) for its title and picture.
async fn extract_id(http: &Http, url: &str, id: &str, read_page: bool) -> Result<Extracted> {
    let id = id.to_string();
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
    let page = if read_page && url.contains("svtplay.se") { http.get_text(url, &[]).await.ok().map(|(_, h)| h) } else { None };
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

    #[test]
    fn series_and_pages() {
        assert_eq!(series("https://www.svtplay.se/rederiet"), Some(("rederiet".into(), None)));
        assert_eq!(series("https://www.svtplay.se/rederiet?tab=season-2-jpmQYgn"), Some(("rederiet".into(), Some("season-2-jpmQYgn".into()))));
        assert_eq!(series("https://www.svtplay.se/video/8y22MvV/aktuellt"), None);
        assert_eq!(series("https://www.svtplay.se/kategori/drama"), None);
        assert_eq!(svt_page("https://www.svt.se/nyheter/svtforum/2023-tungt-ar-for-svensk-media").as_deref(), Some("2023-tungt-ar-for-svensk-media"));
        assert!(svt_page("https://www.svt.se/").is_none());
        let s = serde_json::json!({"name": "Rederiet", "associatedContent": [
            {"id": "season-1-x", "name": "Säsong 1", "items": [{"item": {"videoSvtId": "eyBd9aj"}}]},
            {"id": "season-2-jpmQYgn", "name": "Säsong 2", "items": [{"item": {"videoSvtId": "jNgEavK"}}, {"item": {}}]}]});
        let (e, name) = series_entries(&s, Some("season-2-jpmQYgn"));
        assert_eq!((e.len(), e[0].url.as_str(), name.as_deref()), (1, "https://www.svtplay.se/video/jNgEavK", Some("Säsong 2")));
        assert_eq!(series_entries(&s, None).0.len(), 2);
        let html = r#"<script>window.__URQL_DATA__ = {"1":{"hasNext":false,"data":"{\"page\":{\"topMedia\":{\"svtId\":\"ewqAZv4\"},\"body\":[{\"video\":{\"svtId\":\"jXvk42E\"}},{\"video\":{\"svtId\":\"ewqAZv4\"}}]}}"}};</script>"#;
        assert_eq!(page_video_ids(html), vec!["ewqAZv4".to_string(), "jXvk42E".into()]);
    }
}
