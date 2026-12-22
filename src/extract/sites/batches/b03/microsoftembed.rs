//! Microsoft's video players: microsoft.com's embed player (`/videoplayer/embed/<id>`, the video CMS API), Medius
//! (`medius.microsoft.com/Embed/...`, the HLS in the player page), Microsoft Learn shows and episodes, Learn event
//! sessions (which play through Medius), and Microsoft Build sessions. Smooth Streaming manifests, which dx doesn't
//! download, are asked for as HLS instead (Azure Media Services serves both from one manifest).

use super::common::js_after;
use crate::extract::util::{date_from_unix, html_unescape, jstr, ju64, meta, unix_from_iso, url_ext};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle, Thumbnail};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, PartialEq)]
enum Kind {
    Embed(String),
    Medius(String),
    LearnPlaylist { ty: String, id: String },
    LearnEpisode(String),
    LearnSession(String),
    Build(String),
}

fn kind(url: &str) -> Option<Kind> {
    static RES: std::sync::OnceLock<Vec<Regex>> = std::sync::OnceLock::new();
    let r = RES.get_or_init(|| {
        [
            r"^https?://(?:www\.)?microsoft\.com/(?:[^/]+/)?videoplayer/embed/([a-z0-9A-Z]+)",
            r"^https?://medius\.microsoft\.com/Embed/(?:Video\?id=|video-nc/|VideoDetails/)([\da-f-]+)",
            r"^https?://learn\.microsoft\.com/(?:[\w-]+/)?(shows|events)/([\w-]+)/?(?:[?#]|$)",
            r"^https?://learn\.microsoft\.com/(?:[\w-]+/)?shows/[\w-]+/([^?#/]+)",
            r"^https?://learn\.microsoft\.com/(?:[\w-]+/)?events/[\w-]+/([^?#/]+)",
            r"^https?://build\.microsoft\.com/[\w-]+/sessions(?:/([\da-f-]+)|/?(?:[?#]|$))",
        ]
        .iter()
        .map(|p| Regex::new(p).unwrap())
        .collect()
    });
    let cap = |i: usize| r[i].captures(url);
    if let Some(c) = cap(0) {
        return Some(Kind::Embed(c[1].into()));
    }
    if let Some(c) = cap(1) {
        return Some(Kind::Medius(c[1].into()));
    }
    if let Some(c) = cap(2) {
        return Some(Kind::LearnPlaylist { ty: c[1].into(), id: c[2].into() });
    }
    if let Some(c) = cap(3) {
        return Some(Kind::LearnEpisode(c[1].into()));
    }
    if let Some(c) = cap(4) {
        return Some(Kind::LearnSession(c[1].into()));
    }
    cap(5).map(|c| Kind::Build(c.get(1).map(|m| m.as_str().to_string()).unwrap_or_else(|| "sessions".into())))
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// An Azure Media Services Smooth Streaming manifest (`.../manifest`) as its HLS rendition.
fn ism_as_hls(u: &str) -> String {
    let (base, q) = match u.split_once('?') {
        Some((b, q)) => (b, format!("?{q}")),
        None => (u, String::new()),
    };
    let base = match base.rfind("(format=") {
        Some(i) => &base[..i],
        None => base,
    };
    format!("{base}(format=m3u8-cmaf){q}")
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Embed(id) => embed(http, &id).await,
        Kind::Medius(id) => medius(http, &id).await,
        Kind::LearnPlaylist { ty, id } => learn_playlist(http, url, &ty, &id).await,
        Kind::LearnEpisode(id) => learn_episode(http, url, &id).await,
        Kind::LearnSession(id) => learn_session(http, url, &id).await,
        Kind::Build(id) => build(http, url, &id).await,
    }
}

async fn embed(http: &Http, id: &str) -> Result<Extracted> {
    let v = http
        .get_json(&format!("https://prod-video-cms-rt-microsoft-com.akamaized.net/vhs/api/videos/{id}"), &[])
        .await
        .map_err(|e| if e.code == "HTTP_STATUS" || e.code == "NOT_FOUND" { ExtractError::unavailable(format!("Microsoft video {id} is no longer served ({})", e.message)) } else { e })?;
    let mut formats = Vec::new();
    for (ty, s) in v["streams"].as_object().into_iter().flatten() {
        let Some(u) = jstr(s, &["url"]) else { continue };
        match ty.as_str() {
            "smooth_Streaming" => {}
            "apple_HTTP_Live_Streaming" => formats.push(Format::hls("hls", &u)),
            "mPEG_DASH" => formats.push(Format::dash("dash", &u)),
            _ => {
                let mut f = Format::http(ty, &u, url_ext(&u).as_deref().unwrap_or("mp4"));
                f.height = ju64(s, &["heightPixels"]).map(|h| h as u32);
                f.width = ju64(s, &["widthPixels"]).map(|w| w as u32);
                formats.push(f);
            }
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable(format!("Microsoft video {id} has no stream dx can download")));
    }
    let subtitles = v["captions"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(lang, c)| Some((lang.clone(), vec![Subtitle { url: jstr(c, &["url"])?, ext: "vtt".into(), name: None }])))
        .collect();
    let ts = jstr(&v, &["snippet", "activeStartDate"]).and_then(|d| unix_from_iso(&d));
    Ok(Extracted::Video(Media {
        id: id.into(),
        title: jstr(&v, &["snippet", "title"]).unwrap_or_else(|| id.into()),
        extractor: "MicrosoftEmbed".into(),
        webpage_url: format!("https://www.microsoft.com/en-us/videoplayer/embed/{id}"),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        age_limit: ju64(&v, &["snippet", "minimumAge"]).map(|a| a as u32),
        thumbnails: v["snippet"]["thumbnails"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(_, t)| {
                Some(Thumbnail {
                    url: jstr(t, &["url"])?,
                    width: ju64(t, &["width"]).filter(|w| *w > 0).map(|w| w as u32),
                    height: ju64(t, &["height"]).filter(|h| *h > 0).map(|h| h as u32),
                })
            })
            .collect(),
        formats,
        subtitles,
        ..Default::default()
    }))
}

fn caption_subs(list: &Value) -> BTreeMap<String, Vec<Subtitle>> {
    let mut subs: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for c in list.as_array().into_iter().flatten() {
        let Some(u) = jstr(c, &["src"]).or_else(|| jstr(c, &["url"])) else { continue };
        let lang = jstr(c, &["srclang"]).or_else(|| jstr(c, &["language"])).unwrap_or_else(|| "und".into());
        subs.entry(lang).or_default().push(Subtitle { url: u, ext: "vtt".into(), name: jstr(c, &["label"]) });
    }
    subs
}

async fn medius(http: &Http, id: &str) -> Result<Extracted> {
    let page_url = format!("https://medius.microsoft.com/Embed/video-nc/{id}");
    let (_, page) = http.get_text(&page_url, &[]).await?;
    let mut formats = Vec::new();
    // The player's manifests: "main" (the talk) and others such as "asl" (sign language).
    if let Some(m) = js_after(&page, r#""manifests"\s*:"#) {
        for (name, list) in m.as_object().into_iter().flatten() {
            let best = list.as_array().into_iter().flatten().max_by_key(|x| x["weight"].as_i64().unwrap_or(0));
            let Some(u) = best.and_then(|b| jstr(b, &["manifest"])) else { continue };
            let mut f = if u.contains(".m3u8") { Format::hls(name, &u) } else if u.contains(".mpd") { Format::dash(name, &u) } else { Format::hls(name, &ism_as_hls(&u)) };
            f.preference = Some(if name == "main" { 0 } else { -10 });
            formats.push(f);
        }
    }
    if formats.is_empty() {
        if let Some(c) = Regex::new(r#"StreamUrl\s*=\s*"([^"]+manifest)""#).unwrap().captures(&page) {
            formats.push(Format::hls("hls", &ism_as_hls(&c[1])));
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable(format!("Medius: video {id} has no stream")));
    }
    let mut subtitles = js_after(&page, r"const\s+captionsConfiguration\s*=").map(|c| caption_subs(&c["languageList"])).unwrap_or_default();
    if subtitles.is_empty() {
        for c in Regex::new(r"var\s+file\s+=\s+\{[^}]+'(https://[^']+\.vtt\?[^']+)").unwrap().captures_iter(&page) {
            let u = c[1].to_string();
            let lang = u.split(".vtt").next().and_then(|p| p.rsplit('_').next()).unwrap_or("und").to_string();
            subtitles.entry(lang).or_default().push(Subtitle { url: u, ext: "vtt".into(), name: None });
        }
    }
    Ok(Extracted::Video(Media {
        id: id.into(),
        title: meta(&page, &["og:title"]).unwrap_or_else(|| id.into()),
        extractor: "MicrosoftMedius".into(),
        webpage_url: page_url,
        description: meta(&page, &["og:description"]),
        thumbnail: meta(&page, &["og:image"]),
        formats,
        subtitles,
        ..Default::default()
    }))
}

async fn learn_playlist(http: &Http, url: &str, ty: &str, id: &str) -> Result<Extracted> {
    let (final_url, page) = http.get_text(url, &[]).await?;
    if kind(&final_url).is_none() {
        return Err(ExtractError::unavailable(format!("Microsoft Learn: {ty}/{id} is gone (redirected to {final_url})")));
    }
    let sub = if ty == "shows" { "episodes" } else { "sessions" };
    let mut entries = Vec::new();
    let mut skip = 0usize;
    for _ in 0..100 {
        let v = http.get_json(&format!("https://learn.microsoft.com/api/contentbrowser/search/{ty}/{id}/{sub}?locale=en-us&$skip={skip}"), &[]).await?;
        let paths: Vec<&Value> = v["results"].as_array().into_iter().flatten().filter(|r| r["url"].is_string()).collect();
        for r in &paths {
            let p = jstr(r, &["url"]).unwrap_or_default();
            entries.push(Entry {
                url: format!("https://learn.microsoft.com/en-us{p}"),
                id: jstr(r, &["entry_id"]),
                title: jstr(r, &["title"]),
                duration: ju64(r, &["duration_in_milliseconds"]).map(|d| d as f64 / 1000.0),
                ..Default::default()
            });
        }
        skip += paths.len();
        if paths.is_empty() || skip as u64 >= ju64(&v, &["count"]).unwrap_or(0) {
            break;
        }
    }
    if entries.is_empty() {
        return Err(ExtractError::unavailable(format!("Microsoft Learn: {ty}/{id} has no videos")));
    }
    Ok(Extracted::Playlist(Playlist {
        id: id.into(),
        title: meta(&page, &["og:title"]).unwrap_or_else(|| id.into()),
        extractor: "MicrosoftLearnPlaylist".into(),
        webpage_url: url.into(),
        uploader: None,
        entries,
    }))
}

async fn learn_episode(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let (_, page) = http.get_text(url, &[]).await?;
    let entry = meta(&page, &["entryid"]).ok_or_else(|| ExtractError::unavailable(format!("Microsoft Learn: no video on {id}")))?;
    let v = http.get_json(&format!("https://learn.microsoft.com/api/video/public/v1/entries/{entry}"), &[]).await?;
    let pv = &v["publicVideo"];
    let mut formats = Vec::new();
    if let Some(u) = jstr(pv, &["adaptiveVideoHLSUrl"]) {
        formats.push(Format::hls("hls", &u));
    } else if let Some(u) = jstr(pv, &["adaptiveVideoUrl"]) {
        formats.push(Format::hls("hls", &ism_as_hls(&u)));
    }
    if let Some(u) = jstr(pv, &["adaptiveVideoDashUrl"]) {
        formats.push(Format::dash("dash", &u));
    }
    let res = Regex::new(r"_(\d+)x(\d+)_").unwrap();
    for (k, key) in ["low", "medium", "high"].iter().enumerate() {
        if let Some(u) = jstr(pv, &[&format!("{key}QualityVideoUrl")]) {
            let mut f = Format::http(&format!("video-http-{key}"), &u, "mp4");
            if let Some(c) = res.captures(&u) {
                f.width = c[1].parse().ok();
                f.height = c[2].parse().ok();
            }
            f.preference = Some(k as i32 - 10);
            formats.push(f);
        }
    }
    if let Some(u) = jstr(pv, &["audioUrl"]) {
        formats.push(Format::http("audio-http", &u, url_ext(&u).as_deref().unwrap_or("mp4")).audio_only("aac"));
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable(format!("Microsoft Learn: episode {id} has no stream")));
    }
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for c in pv["captions"].as_array().into_iter().flatten() {
        let Some(u) = jstr(c, &["url"]) else { continue };
        subtitles.entry(jstr(c, &["language"]).unwrap_or_else(|| "und".into())).or_default().push(Subtitle { url: u, ext: "vtt".into(), name: None });
    }
    let ts = jstr(&v, &["createTime"]).and_then(|d| unix_from_iso(&d));
    Ok(Extracted::Video(Media {
        id: entry,
        title: meta(&page, &["og:title"]).or_else(|| jstr(&v, &["title"])).unwrap_or_else(|| id.into()),
        extractor: "MicrosoftLearnEpisode".into(),
        webpage_url: url.into(),
        description: meta(&page, &["og:description"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnails: pv["thumbnailOtherSizes"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(_, u)| Some(Thumbnail { url: u.as_str()?.to_string(), ..Default::default() }))
            .collect(),
        formats,
        subtitles,
        ..Default::default()
    }))
}

async fn learn_session(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let (final_url, page) = http.get_text(url, &[]).await?;
    let ext = meta(&page, &["externalvideourl"]).map(|u| html_unescape(&u)).ok_or_else(|| {
        if kind(&final_url).is_none() {
            ExtractError::unavailable(format!("Microsoft Learn: session {id} is gone (redirected to {final_url})"))
        } else {
            ExtractError::unavailable(format!("Microsoft Learn: session {id} has no video"))
        }
    })?;
    let Some(Kind::Medius(mid)) = kind(&ext) else {
        return Ok(Extracted::Url { url: ext });
    };
    let mut x = medius(http, &mid).await?;
    if let Extracted::Video(m) = &mut x {
        if let Some(t) = meta(&page, &["og:title"]) {
            m.title = t;
        }
        m.description = meta(&page, &["og:description"]).or(m.description.take());
        let ts = meta(&page, &["startdate"]).and_then(|d| unix_from_iso(&d));
        m.timestamp = ts;
        m.upload_date = ts.map(date_from_unix);
        m.webpage_url = url.into();
        m.extractor = "MicrosoftLearnSession".into();
    }
    Ok(x)
}

async fn build(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let all = http
        .get_json("https://api-v2.build.microsoft.com/api/session/all/en-US", &[])
        .await
        .map_err(|e| if e.code == "HTTP_FORBIDDEN" { ExtractError::blocked("build.microsoft.com") } else { e })?;
    let sessions: Vec<&Value> = all.as_array().into_iter().flatten().filter(|s| jstr(s, &["onDemand"]).is_some()).collect();
    if id == "sessions" {
        let entries = sessions
            .iter()
            .map(|s| Entry {
                url: format!("https://build.microsoft.com/en-US/sessions/{}", jstr(s, &["sessionId"]).unwrap_or_default()),
                id: jstr(s, &["sessionId"]),
                title: jstr(s, &["title"]),
                ..Default::default()
            })
            .collect();
        return Ok(Extracted::Playlist(Playlist { id: "sessions".into(), title: "Microsoft Build sessions".into(), extractor: "MicrosoftBuild".into(), webpage_url: url.into(), uploader: None, entries }));
    }
    let s = sessions.into_iter().find(|s| jstr(s, &["sessionId"]).as_deref() == Some(id)).ok_or_else(|| ExtractError::unavailable(format!("Microsoft Build: session {id} has no recording")))?;
    let od = jstr(s, &["onDemand"]).unwrap_or_default();
    let Some(Kind::Medius(mid)) = kind(&od) else {
        return Ok(Extracted::Url { url: od });
    };
    let mut x = medius(http, &mid).await?;
    if let Extracted::Video(m) = &mut x {
        m.id = id.into();
        if let Some(t) = jstr(s, &["title"]) {
            m.title = t;
        }
        m.description = jstr(s, &["description"]).or(m.description.take());
        let ts = jstr(s, &["startDateTime"]).and_then(|d| unix_from_iso(&d));
        m.timestamp = ts;
        m.upload_date = ts.map(date_from_unix);
        m.webpage_url = url.into();
        m.extractor = "MicrosoftBuild".into();
    }
    Ok(x)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds() {
        assert_eq!(kind("https://www.microsoft.com/en-us/videoplayer/embed/RWL07e"), Some(Kind::Embed("RWL07e".into())));
        assert_eq!(kind("https://medius.microsoft.com/Embed/video-nc/9640d86c-f513-4889-959e-5dace86e7d2b"), Some(Kind::Medius("9640d86c-f513-4889-959e-5dace86e7d2b".into())));
        assert_eq!(kind("https://medius.microsoft.com/Embed/Video?id=0dc69bda-079b-4070-a7db-a8da1a06a9c7"), Some(Kind::Medius("0dc69bda-079b-4070-a7db-a8da1a06a9c7".into())));
        assert_eq!(kind("https://medius.microsoft.com/Embed/VideoDetails/78493569-9b3b-4a85-a409-ee76e789e25c"), Some(Kind::Medius("78493569-9b3b-4a85-a409-ee76e789e25c".into())));
        assert_eq!(kind("https://learn.microsoft.com/en-us/shows/bash-for-beginners"), Some(Kind::LearnPlaylist { ty: "shows".into(), id: "bash-for-beginners".into() }));
        assert_eq!(kind("https://learn.microsoft.com/en-us/events/build-2022"), Some(Kind::LearnPlaylist { ty: "events".into(), id: "build-2022".into() }));
        assert_eq!(
            kind("https://learn.microsoft.com/en-us/shows/bash-for-beginners/what-is-the-difference-between-a-terminal-and-a-shell-2-of-20-bash-for-beginners/"),
            Some(Kind::LearnEpisode("what-is-the-difference-between-a-terminal-and-a-shell-2-of-20-bash-for-beginners".into()))
        );
        assert_eq!(kind("https://learn.microsoft.com/en-gb/shows/on-demand-instructor-led-training-series/az-900-module-1"), Some(Kind::LearnEpisode("az-900-module-1".into())));
        assert_eq!(
            kind("https://learn.microsoft.com/en-us/events/build-2022/ts01-rapidly-code-test-ship-from-secure-cloud-developer-environments"),
            Some(Kind::LearnSession("ts01-rapidly-code-test-ship-from-secure-cloud-developer-environments".into()))
        );
        assert_eq!(kind("https://build.microsoft.com/en-US/sessions/b49feb31-afcd-4217-a538-d3ca1d171198?source=sessions"), Some(Kind::Build("b49feb31-afcd-4217-a538-d3ca1d171198".into())));
        assert_eq!(kind("https://build.microsoft.com/en-US/sessions"), Some(Kind::Build("sessions".into())));
        assert_eq!(kind("https://learn.microsoft.com/en-us/"), None);
    }

    #[test]
    fn ism() {
        assert_eq!(ism_as_hls("https://x.streaming.media.azure.net/a/b.ism/manifest"), "https://x.streaming.media.azure.net/a/b.ism/manifest(format=m3u8-cmaf)");
        assert_eq!(ism_as_hls("https://x/b.ism/manifest?tok=1"), "https://x/b.ism/manifest(format=m3u8-cmaf)?tok=1");
    }
}
