//! JTBC (`vod.jtbc.co.kr/player/program/ep<n>`, `/player/clip/vo<n>`, `tv.jtbc.co.kr/{replay,trailer,clip}/pr<n>/pm<n>/
//! <ep|vo><n>`): the VOD API gives the HLS streams and subtitles, the mobile API the title and date. Programs
//! (`vod.jtbc.co.kr/program/pr<n>/replay`, `tv.jtbc.co.kr/replay/pr<n>/pm<n>`) list their replays.

use super::common::cap;
use crate::extract::util::{jstr, url_ext};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle};
use serde_json::Value;

fn video_id(url: &str) -> Option<String> {
    cap(
        r"^https?://(?:vod\.jtbc\.co\.kr/player/(?:program|clip)|tv\.jtbc\.co\.kr/(?:replay|trailer|clip)/pr\d+/pm\d+)/((?:ep|vo)\d+)",
        url,
        "",
    )
}

fn program_id(url: &str) -> Option<String> {
    if video_id(url).is_some() {
        return None;
    }
    cap(r"^https?://(?:vod\.jtbc\.co\.kr/program|tv\.jtbc\.co\.kr/replay)/(pr\d+)/(?:replay|pm\d+)/?(?:$|[?#])", url, "")
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some() || program_id(url).is_some()
}

/// The HLS links of the VOD answer, each its whole-stream playlist rather than a single-quality one.
fn hls_links(v: &Value) -> Vec<String> {
    let re = crate::extract::util::regex_cached(r"/playlist_pd\d+\.m3u8").expect("valid regex");
    let mut out: Vec<String> = Vec::new();
    for (_, s) in v["sources"]["HLS"].as_object().into_iter().flatten() {
        if let Some(f) = jstr(s, &["file"]).filter(|f| f.starts_with("http")) {
            let f = re.replace(&f, "/playlist.m3u8").into_owned();
            if !out.contains(&f) {
                out.push(f);
            }
        }
    }
    out
}

/// `2023.10.08 (일)` -> `20231008`.
fn broadcast_date(s: &str) -> Option<String> {
    let d: String = s.replace('.', "");
    let d = d.trim();
    (d.len() >= 8 && d[..8].chars().all(|c| c.is_ascii_digit())).then(|| d[..8].to_string())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(pid) = program_id(url) {
        return program(http, url, &pid).await;
    }
    let display_id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let id = if display_id.starts_with("vo") {
        display_id.to_uppercase()
    } else {
        let (_, html) = http.get_text(url, &[]).await?;
        cap(r#"data-vod="(VO\d+)""#, &html, "").ok_or_else(|| ExtractError::unavailable("JTBC: no video on this page"))?
    };
    let v = http.get_json(&format!("https://api.jtbc.co.kr/vod/{id}"), &[]).await?;
    if v["block"].as_bool() == Some(true) || v["oversea"].as_bool() == Some(true) && v["sources"].is_null() {
        return Err(ExtractError::new("GEO_BLOCKED", "JTBC: this video is only available in Korea"));
    }
    let links = hls_links(&v);
    if links.is_empty() {
        if v["login"].as_bool() == Some(true) || v["payAmount"].as_i64().unwrap_or(0) > 0 {
            return Err(ExtractError::login("JTBC: this video needs a JTBC account (or a paid pass)"));
        }
        return Err(ExtractError::unavailable("JTBC: this video has no stream"));
    }
    let formats = links.iter().enumerate().map(|(i, l)| Format::hls(if i == 0 { "hls" } else { "hls-alt" }, l)).collect();
    let mut subtitles = std::collections::BTreeMap::new();
    for t in v["tracks"].as_array().into_iter().flatten() {
        let Some(f) = jstr(t, &["file"]).filter(|f| f.starts_with("http")) else { continue };
        let lang = jstr(t, &["label"]).unwrap_or_else(|| "und".into());
        let ext = url_ext(&f).unwrap_or_else(|| "vtt".into());
        subtitles.entry(lang).or_insert_with(Vec::new).push(Subtitle { url: f, ext, name: None });
    }
    let meta = http
        .get_json(&format!("https://now-api.jtbc.co.kr/v1/vod/detail?vodFileId={id}"), &[])
        .await
        .ok()
        .map(|m| m["vodDetail"].clone())
        .unwrap_or(Value::Null);
    let date = jstr(&meta, &["broadcastDate"]).and_then(|d| broadcast_date(&d));
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(&meta, &["vodTitleView"]).or_else(|| jstr(&v, &["title"])).unwrap_or_else(|| id.clone()),
        extractor: "JTBC".into(),
        webpage_url: url.to_string(),
        upload_date: date,
        thumbnail: jstr(&v, &["image"]),
        description: jstr(&meta, &["episodeContents"]).filter(|d| !d.is_empty()),
        formats,
        subtitles,
        ..Default::default()
    }))
}

async fn program(http: &Http, url: &str, pid: &str) -> Result<Extracted> {
    let list = http
        .get_json(&format!("https://now-api.jtbc.co.kr/v1/vodClip/programHome/programReplayVodList?programId={pid}&rowCount=10000"), &[])
        .await?;
    let entries: Vec<Entry> = list["programReplayVodList"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| {
            let ep = jstr(e, &["episodeId"])?.to_lowercase();
            Some(Entry {
                url: format!("https://vod.jtbc.co.kr/player/program/{ep}"),
                id: jstr(e, &["vodFileId"]),
                title: jstr(e, &["vodTitleView"]).or_else(|| jstr(e, &["episodeTitle"])).filter(|t| !t.is_empty()),
                ..Default::default()
            })
        })
        .collect();
    if entries.is_empty() {
        return Err(ExtractError::unavailable("JTBC: this program has no replays"));
    }
    let title = list["programReplayVodList"][0]["programTitle"].as_str().map(str::to_string).unwrap_or_else(|| pid.to_string());
    Ok(Extracted::Playlist(Playlist {
        id: pid.to_string(),
        title,
        extractor: "JTBC:program".into(),
        webpage_url: url.to_string(),
        entries,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(video_id("https://tv.jtbc.co.kr/replay/pr10011629/pm10067930/ep20216321/view").as_deref(), Some("ep20216321"));
        assert_eq!(video_id("https://vod.jtbc.co.kr/player/program/ep20216733").as_deref(), Some("ep20216733"));
        assert_eq!(video_id("https://vod.jtbc.co.kr/player/clip/vo10721270").as_deref(), Some("vo10721270"));
        assert_eq!(video_id("https://tv.jtbc.co.kr/trailer/pr10010392/pm10032526/vo10720912/view").as_deref(), Some("vo10720912"));
        assert_eq!(program_id("https://tv.jtbc.co.kr/replay/pr10010392/pm10032710").as_deref(), Some("pr10010392"));
        assert_eq!(program_id("https://vod.jtbc.co.kr/program/pr10011491/replay").as_deref(), Some("pr10011491"));
        assert_eq!(program_id("https://tv.jtbc.co.kr/replay/pr10011629/pm10067930/ep20216321/view"), None);
    }

    #[test]
    fn parsing() {
        let v = serde_json::json!({"sources": {"HLS": {"ABR_360P": {"file": "https://c/x.mp4/playlist_pd1.m3u8?p=1"}, "ABR_720P": {"file": "https://c/x.mp4/playlist_pd2.m3u8?p=1"}}}});
        assert_eq!(hls_links(&v), vec!["https://c/x.mp4/playlist.m3u8?p=1".to_string()]);
        assert_eq!(broadcast_date("2024.06.03 (월)").as_deref(), Some("20240603"));
    }
}
