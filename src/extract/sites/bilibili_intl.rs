//! Bilibili's international site, Bstation (`bilibili.tv/<lang>/video/<aid>`, `bilibili.tv/<lang>/play/<season>/<ep>`,
//! `biliintl.com`; a whole series, `bilibili.tv/<lang>/play/<season>` or `/media/<season>`, as a playlist of its
//! episodes): the page's JSON-LD names the video, the gateway's `playurl` API gives separate video and audio
//! files, joined after the download. Bstation is not available in every country (`GEO_BLOCKED`), and some episodes
//! need a signed-in session (`--cookies`).

use crate::extract::util::{date_from_iso, host, jnum, jstr, json_ld, meta, parse_duration, path_parts, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;

const REFERER: &str = "https://www.bilibili.tv/";

pub fn matches(url: &str) -> bool {
    ids(url).is_some() || series(url).is_some()
}

/// A series (`bilibili.tv/<lang>/play/<season>`, `/media/<season>`): its season id.
fn series(url: &str) -> Option<String> {
    if !matches!(host(url).as_str(), "bilibili.tv" | "biliintl.com") {
        return None;
    }
    let p = path_parts(url);
    let mut parts: Vec<&str> = p.iter().map(String::as_str).collect();
    if parts.first().is_some_and(|l| l.len() == 2 && l.chars().all(|c| c.is_ascii_alphabetic())) {
        parts.remove(0);
    }
    match parts.as_slice() {
        ["play" | "media", id] if !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()) => Some(id.to_string()),
        _ => None,
    }
}

/// The episodes of a series, as links to their pages.
async fn extract_series(http: &Http, url: &str, season: &str) -> Result<Extracted> {
    let api = "https://api.bilibili.tv/intl/gateway/web/v2/ogv/play";
    let eps = gateway_data(&http.get_json(&format!("{api}/episodes?season_id={season}&platform=web"), &[("Referer", REFERER)]).await?)?;
    let info = http
        .get_json(&format!("{api}/season_info?season_id={season}&platform=web"), &[("Referer", REFERER)])
        .await
        .ok()
        .and_then(|r| gateway_data(&r).ok())
        .map(|d| d["season"].clone())
        .unwrap_or(Value::Null);
    let lang = path_parts(url).first().filter(|l| l.len() == 2 && l.chars().all(|c| c.is_ascii_alphabetic())).map(|l| l.to_ascii_lowercase()).unwrap_or_else(|| "en".into());
    let entries = eps["sections"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|s| s["episodes"].as_array().into_iter().flatten())
        .filter_map(|e| {
            let ep = jstr(e, &["episode_id"])?;
            let title = jstr(e, &["title_display"]).or_else(|| {
                let t = [jstr(e, &["short_title_display"]), jstr(e, &["long_title_display"])].into_iter().flatten().collect::<Vec<_>>().join(" - ");
                (!t.is_empty()).then_some(t)
            });
            Some(Entry { url: format!("https://www.bilibili.tv/{lang}/play/{season}/{ep}"), id: Some(ep), title, duration: None, uploader: None })
        })
        .collect();
    Ok(Extracted::Playlist(Playlist {
        id: season.to_string(),
        title: jstr(&info, &["title"]).unwrap_or_else(|| season.to_string()),
        extractor: "biliIntl:series".into(),
        webpage_url: url.split(['?', '#']).next().unwrap_or(url).to_string(),
        uploader: None,
        entries,
    }))
}

/// (episode id, aid): one of the two.
fn ids(url: &str) -> Option<(Option<String>, Option<String>)> {
    if !matches!(host(url).as_str(), "bilibili.tv" | "biliintl.com") {
        return None;
    }
    let p = path_parts(url);
    let mut parts: Vec<&str> = p.iter().map(String::as_str).collect();
    // An optional language: `/en/`, `/th/`, `/EN/`.
    if parts.first().is_some_and(|l| l.len() == 2 && l.chars().all(|c| c.is_ascii_alphabetic())) {
        parts.remove(0);
    }
    let num = |s: &str| (!s.is_empty() && s.chars().all(|c| c.is_ascii_digit())).then(|| s.to_string());
    match parts.as_slice() {
        ["video", aid] => Some((None, Some(num(aid)?))),
        ["play", season, ep] => {
            num(season)?;
            Some((Some(num(ep)?), None))
        }
        _ => None,
    }
}

/// The `data` of a gateway answer, or the error it stands for.
fn gateway_data(r: &Value) -> Result<Value> {
    match r["code"].as_i64().unwrap_or(0) {
        0 => Ok(r["data"].clone()),
        10004004 | 10004005 | 10023006 => Err(ExtractError::login("Bstation: this video needs a signed-in session (--cookies)")),
        10004001 | 10015001 => Err(ExtractError::new("GEO_BLOCKED", "Bstation: this video is not available in your country (try --proxy)")),
        c => Err(ExtractError::unavailable(format!("Bstation: {}", jstr(r, &["message"]).unwrap_or_else(|| format!("error {c}"))))),
    }
}

fn formats_from(playurl: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    for v in playurl["video"].as_array().into_iter().flatten() {
        let res = &v["video_resource"];
        let Some(u) = jstr(res, &["url"]) else { continue };
        let h = jnum(res, &["height"]).map(|x| x as u32);
        let mut f = Format::http(&format!("{}-{}", jstr(&v["stream_info"], &["quality"]).unwrap_or_else(|| "v".into()), h.unwrap_or(0)), &u, "mp4")
            .header("Referer", REFERER);
        f.vcodec = jstr(res, &["codecs"]);
        f.acodec = Some("none".into());
        f.width = jnum(res, &["width"]).map(|x| x as u32);
        f.height = h;
        f.tbr = jnum(res, &["bandwidth"]).map(|b| b / 1000.0);
        f.filesize = jnum(res, &["size"]).map(|x| x as u64);
        f.format_note = jstr(&v["stream_info"], &["desc_words"]);
        out.push(f);
    }
    for (i, a) in playurl["audio_resource"].as_array().into_iter().flatten().enumerate() {
        let Some(u) = jstr(a, &["url"]) else { continue };
        let codecs = jstr(a, &["codecs"]).unwrap_or_else(|| "mp4a.40.2".into());
        let mut f = Format::http(&format!("audio-{}", jstr(a, &["quality"]).unwrap_or_else(|| i.to_string())), &u, "m4a")
            .header("Referer", REFERER)
            .audio_only(&codecs);
        f.abr = jnum(a, &["bandwidth"]).map(|b| b / 1000.0);
        f.tbr = f.abr;
        f.filesize = jnum(a, &["size"]).map(|x| x as u64);
        out.push(f);
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(season) = series(url) {
        return extract_series(http, url, &season).await;
    }
    let (ep, aid) = ids(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let id = ep.clone().or(aid.clone()).unwrap_or_default();
    let q = match (&ep, &aid) {
        (Some(e), _) => format!("ep_id={e}"),
        (_, Some(a)) => format!("aid={a}"),
        _ => unreachable!(),
    };
    let r = http.get_json(&format!("https://api.bilibili.tv/intl/gateway/web/playurl?platform=web&{q}"), &[("Referer", REFERER)]).await?;
    let data = gateway_data(&r)?;
    let formats = formats_from(&data["playurl"]);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Bstation returned no streams"));
    }
    // The page for the title and the rest; the formats don't depend on it.
    let html = http.get_text(url, &[]).await.map(|(_, h)| h).unwrap_or_default();
    let ld = json_ld(&html).into_iter().find(|v| jstr(v, &["@type"]).as_deref() == Some("VideoObject")).unwrap_or(Value::Null);
    let title = jstr(&ld, &["name"]).or_else(|| meta(&html, &["og:title"])).map(|t| t.trim_end_matches(" - BiliBili").to_string()).unwrap_or_else(|| id.clone());
    let date = jstr(&ld, &["uploadDate"]);
    let ts = date.as_deref().and_then(unix_from_iso);
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title,
        extractor: "biliintl".into(),
        webpage_url: url.split(['?', '#']).next().unwrap_or(url).to_string(),
        description: jstr(&ld, &["description"]).or_else(|| meta(&html, &["og:description"])).map(|d| d.trim().to_string()).filter(|d| !d.is_empty()),
        duration: jstr(&ld, &["duration"]).and_then(|d| parse_duration(&d)).or_else(|| jnum(&data, &["playurl", "duration"]).map(|ms| ms / 1000.0)),
        timestamp: ts,
        upload_date: date.as_deref().and_then(date_from_iso),
        thumbnail: jpath_first(&ld["thumbnailUrl"]).or_else(|| meta(&html, &["og:image"])),
        formats,
        http_headers: [("Referer".to_string(), REFERER.to_string())].into(),
        ..Default::default()
    }))
}

/// A string, or the first string of an array.
fn jpath_first(v: &Value) -> Option<String> {
    match v {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Array(a) => a.iter().find_map(jpath_first),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_errors_and_formats() {
        assert_eq!(ids("https://www.bilibili.tv/en/video/2045730385"), Some((None, Some("2045730385".into()))));
        assert_eq!(ids("https://www.bilibili.tv/EN/video/2019955076"), Some((None, Some("2019955076".into()))));
        assert_eq!(ids("https://www.bilibili.tv/video/2019955076"), Some((None, Some("2019955076".into()))));
        assert_eq!(ids("https://www.bilibili.tv/en/play/34613/341736"), Some((Some("341736".into()), None)));
        assert_eq!(ids("https://www.biliintl.com/en/play/34613/341736"), Some((Some("341736".into()), None)));
        assert_eq!(ids("https://www.bilibili.tv/en/anime"), None);
        assert_eq!(series("https://www.bilibili.tv/en/play/34613").as_deref(), Some("34613"));
        assert_eq!(series("https://www.bilibili.tv/en/media/1048837").as_deref(), Some("1048837"));
        assert_eq!(series("https://www.biliintl.com/EN/play/34613").as_deref(), Some("34613"));
        assert_eq!(series("https://www.bilibili.tv/en/play/34613/341736"), None);
        assert_eq!(ids("https://www.bilibili.tv/en/play/34613"), None);
        assert_eq!(gateway_data(&serde_json::json!({"code": 10015001, "message": "x"})).unwrap_err().code, "GEO_BLOCKED");
        assert_eq!(gateway_data(&serde_json::json!({"code": 10004004})).unwrap_err().code, "LOGIN_REQUIRED");
        let p = serde_json::json!({"video": [{"video_resource": {"url": "https://up/v.m4s", "width": 1920, "height": 1080, "codecs": "avc1.640032", "bandwidth": 1500000},
            "stream_info": {"quality": 80, "desc_words": "1080P"}}], "audio_resource": [{"url": "https://up/a.m4s", "codecs": "mp4a.40.2", "quality": 30280, "bandwidth": 128000}]});
        let f = formats_from(&p);
        assert_eq!(f.iter().map(|f| f.format_id.as_str()).collect::<Vec<_>>(), vec!["80-1080", "audio-30280"]);
        assert!(f[0].is_video_only() && f[1].is_audio_only());
    }
}
