//! 10 (10play, `10.com.au` / `10play.com.au`): episodes and extras (`.../<slug>/tpv<6 digits><5 letters>`) and season
//! pages (`/<show>/episodes/<season>`). Metadata from the videos API, the stream from the playback API, whose
//! `x-dai-auth` header opens a Google DAI stream. Australia only (GEO_BLOCKED elsewhere: the API answers "Error 54113").
//! Playback needs a signed-in account: yt-dlp signs in with a password, which dx doesn't take; a session's bearer token
//! can be passed with `--add-header "Authorization:Bearer <token>"`, else the answer is LOGIN_REQUIRED.

use super::common::{get_text_status, re};
use crate::extract::util::{date_from_unix, jnum, jstr, url_join};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle};
use serde_json::Value;
use std::sync::OnceLock;

fn video_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?10(?:play)?\.com\.au/(?:[^/?#]+/)+(tpv\d{6}[a-z]{5})").captures(url).map(|c| c[1].to_string())
}

fn season(url: &str) -> Option<(String, String)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"^https?://(?:www\.)?10(?:play)?\.com\.au/([^/?#]+)/episodes/([^/?#]+)/?(?:$|[?#])").captures(url)?;
    Some((c[1].to_string(), c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some() || season(url).is_some()
}

fn age_limit(classification: &str) -> Option<u32> {
    Some(match classification {
        "G" => 0,
        "PG" | "M" | "MA" | "MA15+" => 15,
        "R" | "X" => 18,
        _ => return None,
    })
}

fn geo() -> ExtractError {
    ExtractError::new("GEO_BLOCKED", "10play: this video plays only in Australia (try --proxy)")
}

/// The video's metadata from the videos API answer.
fn base_media(data: &Value, id: &str, url: &str) -> Media {
    let ts = jnum(data, &["published"]).map(|n| n as i64);
    let mut m = Media {
        id: jstr(data, &["altId"]).unwrap_or_else(|| id.to_string()),
        title: jstr(data, &["subtitle"]).or_else(|| jstr(data, &["title"])).unwrap_or_else(|| id.to_string()),
        extractor: "10play".into(),
        webpage_url: url.to_string(),
        uploader: Some("Channel 10".into()),
        uploader_id: Some("2199827728001".into()),
        description: jstr(data, &["description"]),
        duration: jnum(data, &["duration"]),
        age_limit: jstr(data, &["classification"]).and_then(|c| age_limit(&c)),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        ..Default::default()
    };
    if let Some(c) = jstr(data, &["captionUrl"]).filter(|u| u.starts_with("http")) {
        m.subtitles.insert("en".into(), vec![Subtitle { url: c.clone(), ext: crate::extract::util::url_ext(&c).unwrap_or_else(|| "vtt".into()), name: None }]);
    }
    m
}

async fn video(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let (status, _, body) = get_text_status(http, &format!("https://10.com.au/api/v1/videos/{id}"), &[]).await?;
    if status == 403 && body.contains("Error 54113") {
        return Err(geo());
    }
    if status >= 400 {
        return Err(ExtractError::new(if status == 404 { "NOT_FOUND" } else { "HTTP_STATUS" }, format!("10play: the videos API answered {status}")));
    }
    let data: Value = serde_json::from_str(&body).map_err(|e| ExtractError::parse(format!("10play: videos API not JSON ({e})")))?;
    let mut media = base_media(&data, id, url);

    let playback = format!("https://10.com.au/api/v1/videos/playback/{id}/?platform=samsung");
    let mut rb = http.client().get(&playback).header("User-Agent", &http.user_agent).header("TP-AcceptFeature", "v1/fw;v1/drm");
    for (k, v) in &http.extra_headers {
        rb = rb.header(k.as_str(), v.as_str());
    }
    let r = rb.send().await.map_err(|e| ExtractError::new("NETWORK", format!("{playback}: {e}")))?;
    let st = r.status().as_u16();
    if st == 403 {
        return Err(ExtractError::login("10play: playback needs a signed-in 10 account (pass its bearer token with --add-header \"Authorization:Bearer <token>\")"));
    }
    if st >= 400 {
        return Err(ExtractError::new("HTTP_STATUS", format!("10play: the playback API answered {st}")));
    }
    let auth = r.headers().get("x-dai-auth").and_then(|v| v.to_str().ok()).map(str::to_string);
    let pb: Value = r.json().await.map_err(|e| ExtractError::parse(format!("10play: playback answer not JSON ({e})")))?;
    let auth = auth.ok_or_else(|| ExtractError::parse("10play: no DAI auth token in the playback answer"))?;
    let (Some(source), Some(vid)) = (jstr(&pb, &["dai", "contentSourceId"]), jstr(&pb, &["dai", "videoId"])) else {
        return Err(ExtractError::parse("10play: no DAI stream ids in the playback answer"));
    };
    let dai = http
        .post_form(&format!("https://pubads.g.doubleclick.net/ondemand/hls/content/{source}/vid/{vid}/streams"), &[("auth-token", auth.as_str())], &[])
        .await?;
    let dai: Value = serde_json::from_str(&dai).map_err(|e| ExtractError::parse(format!("10play: DAI answer not JSON ({e})")))?;
    let manifest = jstr(&dai, &["stream_manifest"]).ok_or_else(|| ExtractError::parse("10play: no stream manifest from DAI"))?;
    media.formats.push(Format::hls("hls", &manifest));
    Ok(Extracted::Video(media))
}

/// The season page's episodes carousel: (playlist id, load-more link).
fn carousel(info: &Value) -> Option<(String, String)> {
    let comps = info["content"][0]["components"].as_array()?;
    let c = comps
        .iter()
        .find(|c| jstr(c, &["title"]).is_some_and(|t| t.eq_ignore_ascii_case("episodes")))
        .or_else(|| comps.iter().find(|c| c.is_object()))?;
    Some((jstr(c, &["tpId"])?, jstr(c, &["loadMoreUrl"])?))
}

async fn season_list(http: &Http, url: &str, show: &str, season: &str) -> Result<Extracted> {
    let (status, _, body) = get_text_status(http, &format!("https://10.com.au/api/shows/{show}/episodes/{season}"), &[]).await?;
    if status == 403 && body.contains("Error 54113") {
        return Err(geo());
    }
    let info: Value = serde_json::from_str(&body).map_err(|_| ExtractError::new("HTTP_STATUS", format!("10play: the shows API answered {status}")))?;
    let (pid, more) = carousel(&info).ok_or_else(|| ExtractError::parse("10play: no episodes on this season page"))?;
    let more = url_join(url, &more);
    let mut entries: Vec<Entry> = Vec::new();
    let mut skip: Vec<String> = Vec::new();
    for _ in 0..50 {
        let q: String = skip.iter().map(|s| format!("&skipIds%5B%5D={}", crate::extract::util::enc(s))).collect();
        let sep = if more.contains('?') { "" } else { "?" };
        let page = http.get_json(&format!("{more}{sep}{q}"), &[]).await?;
        let items = page["items"].as_array().cloned().unwrap_or_default();
        for ep in &items {
            if let Some(id) = ep["id"].as_str().map(str::to_string).or_else(|| ep["id"].as_i64().map(|i| i.to_string())) {
                skip.push(id);
            }
            if let Some(l) = jstr(ep, &["cardLink"]) {
                entries.push(Entry { url: url_join(url, &l), title: jstr(ep, &["title"]), ..Default::default() });
            }
        }
        if items.is_empty() || page["hasMore"].as_bool() != Some(true) {
            break;
        }
    }
    Ok(Extracted::Playlist(Playlist {
        id: pid,
        title: jstr(&info, &["content", "0", "title"]).unwrap_or_else(|| format!("{show} {season}")),
        extractor: "10play:season".into(),
        webpage_url: url.to_string(),
        entries,
        ..Default::default()
    }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(id) = video_id(url) {
        return video(http, url, &id).await;
    }
    let (show, s) = season(url).ok_or_else(|| ExtractError::unsupported(url))?;
    season_list(http, url, &show, &s).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links() {
        assert_eq!(video_id("https://10.com.au/neighbours/episodes/season-42/episode-9107/tpv240902nzqyp").as_deref(), Some("tpv240902nzqyp"));
        assert!(matches("https://10play.com.au/how-to-stay-married/web-extras/season-1/terrys-talks-ep-1-embracing-change/tpv190915ylupc"));
        assert_eq!(season("https://10.com.au/masterchef/episodes/season-15"), Some(("masterchef".into(), "season-15".into())));
        assert!(matches("https://10play.com.au/the-bold-and-the-beautiful-fast-tracked/episodes/season-2024"));
        assert!(season("https://10.com.au/masterchef/episodes/season-15/episode-2/tpv240228pofvt").is_none());
        assert!(!matches("https://10.com.au/masterchef"));
    }

    #[test]
    fn metadata_and_carousel() {
        let d = json!({"altId": "tpv240902nzqyp", "subtitle": "Episode 9107", "title": "Neighbours", "classification": "PG",
            "duration": 1318, "published": 1725310800, "captionUrl": "https://x/c.vtt"});
        let m = base_media(&d, "x", "u");
        assert_eq!(m.title, "Episode 9107");
        assert_eq!(m.age_limit, Some(15));
        assert_eq!(m.upload_date.as_deref(), Some("20240902"));
        assert!(m.subtitles.contains_key("en"));
        let info = json!({"content": [{"title": "Season 15", "components": [{"title": "Clips"}, {"title": "Episodes", "tpId": "p1", "loadMoreUrl": "/api/x"}]}]});
        assert_eq!(carousel(&info), Some(("p1".into(), "/api/x".into())));
    }
}
