//! The Daily Wire: episodes and videos (`dailywire.com/episode/<slug>`, `/videos/<slug>`) and podcast episodes
//! (`/podcasts/<show>/<slug>`). The page's Next.js data holds the episode: today a Mux playback id with its signed
//! token (HLS from `stream.mux.com`), on older pages the segments' video/audio links. Members-only episodes answer
//! LOGIN_REQUIRED unless `--cookies` carry a member's session.

use super::common::{next_data, page, re, set_time};
use crate::extract::util::{enc, jnum, jpath, jstr, unix_from_iso, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;
use std::sync::OnceLock;

/// (kind, slug): kind is `episode`, `videos` or `podcasts`.
fn kind(url: &str) -> Option<(String, String)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    static POD: OnceLock<regex::Regex> = OnceLock::new();
    if let Some(c) = re(&RE, r"^https?://(?:www\.)dailywire\.com/(episode|videos)/([\w-]+)").captures(url) {
        return Some((c[1].to_string(), c[2].to_string()));
    }
    re(&POD, r"^https?://(?:www\.)dailywire\.com/podcasts/[\w-]+/([\w-]+)").captures(url).map(|c| ("podcasts".to_string(), c[1].to_string()))
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// The episode object of the page data.
fn episode<'a>(data: &'a Value, kind: &str) -> Option<&'a Value> {
    let pp = &data["props"]["pageProps"];
    let paths: &[&[&str]] = match kind {
        "episode" => &[&["episodeData", "episode"], &["initialEpisode"]],
        "videos" => &[&["videoData", "video"], &["initialVideo"], &["initialEpisode"]],
        _ => &[&["episode"], &["initialEpisode"]],
    };
    paths.iter().find_map(|p| jpath(pp, p).filter(|v| v.is_object()))
}

/// The episode's formats: its Mux stream, or the old segment links.
fn formats(ep: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    if let Some(id) = jstr(ep, &["muxPlaybackId"]).filter(|s| !s.is_empty()) {
        let mut u = format!("https://stream.mux.com/{id}.m3u8");
        if let Some(t) = jstr(ep, &["muxPlaybackToken"]).filter(|s| !s.is_empty()) {
            u += &format!("?token={}", enc(&t));
        }
        out.push(Format::hls("hls", &u));
    }
    let mut links: Vec<String> = Vec::new();
    for seg in ep["segments"].as_array().into_iter().flatten().chain(ep["videoUrl"].as_array().into_iter().flatten()) {
        for k in ["video", "audio"] {
            if let Some(u) = jstr(seg, &[k]).filter(|u| u.starts_with("http")) {
                links.push(u);
            }
        }
    }
    for (i, u) in links.iter().enumerate() {
        match url_ext(u).as_deref() {
            Some("m3u8") => out.push(Format::hls(&format!("hls-{i}"), u)),
            ext => {
                let ext = ext.unwrap_or("mp4").to_string();
                let mut f = Format::http(&format!("{ext}-{i}"), u, &ext);
                if matches!(ext.as_str(), "mp3" | "m4a" | "aac") {
                    f.vcodec = Some("none".into());
                }
                out.push(f);
            }
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (kind, slug) = kind(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (final_url, html) = page(http, url, "Daily Wire").await?;
    if !final_url.contains(&slug) {
        return Err(ExtractError::unavailable("Daily Wire: this episode is gone (the site redirects to its front page)"));
    }
    let data = next_data(&html).ok_or_else(|| ExtractError::parse("Daily Wire: no page data"))?;
    let ep = episode(&data, &kind).ok_or_else(|| ExtractError::unavailable("Daily Wire: no episode on this page"))?;
    let id = jstr(ep, &["id"]).unwrap_or_else(|| slug.clone());
    let mut formats = formats(ep);
    if kind == "podcasts" && formats.is_empty() {
        if let Some(audio) = jstr(ep, &["audioMuxPlaybackId"]).filter(|a| !a.is_empty()) {
            formats.push(Format::http("m4a", &format!("https://stream.media.dailywire.com/{audio}/audio.m4a"), "m4a").audio_only("mp4a.40.2"));
        }
    }
    if formats.is_empty() {
        if jstr(ep, &["muxDrmToken"]).is_some_and(|t| !t.is_empty()) {
            return Err(ExtractError::drm("Daily Wire"));
        }
        return Err(ExtractError::login("Daily Wire: this episode is for members (try --cookies)"));
    }
    let creator = [jstr(ep, &["createdBy", "firstName"]), jstr(ep, &["createdBy", "lastName"])].into_iter().flatten().collect::<Vec<_>>().join(" ");
    let mut m = Media {
        id,
        title: jstr(ep, &["title"]).or_else(|| jstr(ep, &["name"])).unwrap_or(slug),
        extractor: if kind == "podcasts" { "DailyWirePodcast" } else { "DailyWire" }.into(),
        webpage_url: url.into(),
        description: jstr(ep, &["description"]),
        uploader: Some(creator).filter(|c| !c.is_empty()).or_else(|| jstr(ep, &["host", "name"])),
        channel: jstr(ep, &["show", "name"]).or_else(|| jstr(ep, &["show", "title"])),
        channel_id: jstr(ep, &["show", "id"]),
        duration: jnum(ep, &["duration"]),
        is_live: ep["isLive"].as_bool().or(ep["isLiveEvent"].as_bool()),
        thumbnail: jstr(ep, &["images", "thumbnail", "land"]).or_else(|| jstr(ep, &["image"])),
        formats,
        ..Default::default()
    };
    set_time(&mut m, jstr(ep, &["publishedAt"]).and_then(|t| unix_from_iso(&t)));
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links_and_formats() {
        assert_eq!(kind("https://www.dailywire.com/episode/1-fauci"), Some(("episode".into(), "1-fauci".into())));
        assert_eq!(kind("https://www.dailywire.com/videos/the-hyperions"), Some(("videos".into(), "the-hyperions".into())));
        assert_eq!(kind("https://www.dailywire.com/podcasts/morning-wire/get-ready-for-recession-6-15-22"), Some(("podcasts".into(), "get-ready-for-recession-6-15-22".into())));
        assert!(!matches("https://www.dailywire.com/news/x"));
        let d = json!({"props":{"pageProps":{"initialEpisode":{"id":"a","muxPlaybackId":"Alps","muxPlaybackToken":"t.k"}}}});
        let ep = episode(&d, "episode").unwrap();
        assert_eq!(formats(ep)[0].url, "https://stream.mux.com/Alps.m3u8?token=t.k");
        let old = json!({"segments":[{"video":"https://x/a.m3u8","audio":"https://x/a.mp3"}]});
        let f = formats(&old);
        assert_eq!(f.len(), 2);
        assert_eq!(f[1].vcodec.as_deref(), Some("none"));
    }
}
