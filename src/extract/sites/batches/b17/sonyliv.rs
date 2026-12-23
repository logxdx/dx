//! SonyLIV (`sonyliv.com/shows|sports/<show>/<slug>-<id>`, `/movies|clip|trailer|music-videos/<slug>-<id>`, `sonyliv:<id>`)
//! and its shows (`sonyliv.com/shows/<slug>-<10-digit id>`). A guest security token from `GETTOKEN`, then
//! `CONTENT/VIDEOURL/VOD/<id>` (a DASH manifest, with an HLS twin) and `DETAIL/<id>` for the metadata. Subscription
//! titles answer LOGIN_REQUIRED (an `authorization` header can be given with `--add-header`), encrypted ones
//! DRM_PROTECTED, and outside India GEO_BLOCKED.

use crate::extract::util::{date_from_unix, jstr};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle};
use serde_json::Value;
use std::collections::BTreeMap;

const API: &str = "https://apiv2.sonyliv.com/AGL";

#[derive(Debug, PartialEq)]
enum Kind {
    Video(String),
    Series(String),
}

fn kind(url: &str) -> Option<Kind> {
    if let Some(c) = crate::extract::util::regex_cached(r"^https?://(?:www\.)?sonyliv\.com/shows/[^/?#&]+-(\d{10})/?(?:$|[?#])").ok()?.captures(url) {
        return Some(Kind::Series(c[1].to_string()));
    }
    let re = crate::extract::util::regex_cached(r"^(?:sonyliv:|https?://(?:www\.)?sonyliv\.com/(?:s(?:how|port)s/[^/]+|movies|clip|trailer|music-videos)/[^/?#&]+-)(\d+)").ok()?;
    re.captures(url).map(|c| Kind::Video(c[1].to_string()))
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

async fn token(http: &Http) -> Result<String> {
    let t = http.get_json(&format!("{API}/1.4/A/ENG/WEB/ALL/GETTOKEN"), &[("Accept", "application/json, text/plain, */*"), ("Referer", "https://www.sonyliv.com")]).await?;
    jstr(&t, &["resultObj"]).ok_or_else(|| ExtractError::parse("SonyLIV: no security token"))
}

/// A SonyLIV API answer's `resultObj`, with its refusals turned into dx errors.
async fn call(http: &Http, tok: &str, path: &str) -> Result<Value> {
    let (status, v) = http.get_json_status(&format!("{API}/{path}"), &[("security_token", tok), ("Accept", "application/json, text/plain, */*")]).await?;
    let msg = v["message"].as_str().unwrap_or("").to_string();
    match status {
        406 if msg == "Please subscribe to watch this content" => Err(ExtractError::login("SonyLIV: this title needs a subscription (sign in with --cookies or an authorization header)")),
        403 if msg == "Geoblocked Country" => Err(ExtractError::new("GEO_BLOCKED", "SonyLIV: this title plays only in India")),
        s if s >= 400 => Err(ExtractError::unavailable(format!("SonyLIV: {}", if msg.is_empty() { format!("HTTP {s}") } else { msg }))),
        _ => Ok(v["resultObj"].clone()),
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Video(id) => video(http, url, &id).await,
        Kind::Series(id) => series(http, url, &id).await,
    }
}

async fn video(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let tok = token(http).await?;
    let content = call(http, &tok, &format!("1.5/A/ENG/WEB/IN/CONTENT/VIDEOURL/VOD/{id}")).await?;
    if content["isEncrypted"].as_bool() == Some(true) {
        return Err(ExtractError::drm("SonyLIV"));
    }
    let dash = jstr(&content, &["videoURL"]).ok_or_else(|| ExtractError::unavailable("SonyLIV gave no stream for this title"))?;
    let session = format!("{:032x}-{}", (super::common::rand_u64() as u128) << 64 | super::common::rand_u64() as u128, super::common::now() * 1000);
    let mut formats = vec![Format::dash("dash", &dash).header("x-playback-session-id", &session)];
    // The HLS twin yt-dlp tries; many titles don't have one (the CDN refuses it), so it is kept only when it answers.
    let hls = dash.replace(".mpd", ".m3u8").replace("/DASH/", "/HLS/");
    if hls != dash && http.get_text(&hls, &[("x-playback-session-id", &session)]).await.is_ok_and(|(_, t)| t.starts_with("#EXTM3U")) {
        formats.push(Format::hls("hls", &hls).header("x-playback-session-id", &session));
    }
    let detail = call(http, &tok, &format!("1.6/A/ENG/WEB/IN/DETAIL/{id}")).await.unwrap_or_default();
    let md = &detail["containers"][0]["metadata"];
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for s in content["subtitle"].as_array().into_iter().flatten() {
        if let Some(u) = jstr(s, &["subtitleUrl"]) {
            let ext = crate::extract::util::url_ext(&u).unwrap_or_else(|| "vtt".into());
            subtitles.entry(jstr(s, &["subtitleLanguageName"]).unwrap_or_else(|| "ENG".into())).or_default().push(Subtitle { url: u, ext, name: None });
        }
    }
    let ts = md["creationDate"].as_f64().map(|ms| (ms / 1000.0) as i64);
    let title = jstr(md, &["episodeTitle"]).or_else(|| jstr(md, &["title"])).unwrap_or_else(|| id.to_string());
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title,
        extractor: "SonyLIV".into(),
        webpage_url: if url.starts_with("http") { url.to_string() } else { format!("https://www.sonyliv.com/movies/title-{id}") },
        description: jstr(md, &["longDescription"]).or_else(|| jstr(md, &["shortDescription"])),
        thumbnail: jstr(&content, &["posterURL"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: md["duration"].as_f64(),
        channel: jstr(md, &["title"]).filter(|_| md["episodeTitle"].is_string()),
        subtitles,
        formats,
        ..Default::default()
    }))
}

async fn series(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let tok = token(http).await?;
    let d = call(http, &tok, &format!("1.9/R/ENG/WEB/IN/DL/DETAIL/{id}?kids_safe=false&from=0&to=49")).await?;
    let title = jstr(&d, &["containers", "0", "metadata", "title"]).unwrap_or_else(|| id.to_string());
    let is_id = |v: &Value| v["id"].as_u64().is_some() || v["id"].as_str().is_some_and(|s| s.parse::<u64>().is_ok());
    let seasons: Vec<Value> = d["containers"][0]["containers"].as_array().into_iter().flatten().filter(|s| is_id(s)).cloned().collect();
    // An episode's link: the show's link and `<slug>-<id>` (any slug).
    let base = url.split(['?', '#']).next().unwrap_or(url).trim_end_matches('/').to_string();
    let mut entries = Vec::new();
    for s in &seasons {
        let sid = jstr(s, &["id"]).unwrap_or_default();
        let mut cursor = 0;
        for _ in 0..50 {
            let path = format!("1.4/R/ENG/WEB/IN/CONTENT/DETAIL/BUNDLE/{sid}?from={cursor}&to={}&orderBy=episodeNumber&sortOrder=asc", cursor + 99);
            let page = call(http, &tok, &path).await?;
            let eps: Vec<&Value> = page["containers"][0]["containers"].as_array().into_iter().flatten().filter(|e| is_id(e)).collect();
            if eps.is_empty() {
                break;
            }
            for e in eps {
                let vid = jstr(e, &["id"]).unwrap_or_default();
                entries.push(Entry { url: format!("{base}/episode-{vid}"), id: Some(vid), title: jstr(e, &["metadata", "episodeTitle"]), duration: e["metadata"]["duration"].as_f64(), ..Default::default() });
            }
            cursor += 100;
        }
    }
    Ok(Extracted::Playlist(Playlist { id: id.to_string(), title, extractor: "SonyLIVSeries".into(), webpage_url: url.to_string(), entries, ..Default::default() }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds() {
        let v = |s: &str| Some(Kind::Video(s.into()));
        assert_eq!(kind("https://www.sonyliv.com/shows/bachelors-delight-1700000113/achaari-cheese-toast-1000022678?watch=true"), v("1000022678"));
        assert_eq!(kind("https://www.sonyliv.com/movies/tahalka-1000050121?watch=true"), v("1000050121"));
        assert_eq!(kind("https://www.sonyliv.com/clip/jigarbaaz-1000098925"), v("1000098925"));
        assert_eq!(kind("https://www.sonyliv.com/trailer/sandwiched-forever-1000100286?watch=true"), v("1000100286"));
        assert_eq!(kind("https://www.sonyliv.com/sports/india-tour-of-australia-2020-21-1700000286/cricket-hls-day-3-1st-test-aus-vs-ind-19-dec-2020-1000100959?watch=true"), v("1000100959"));
        assert_eq!(kind("https://www.sonyliv.com/music-videos/yeh-un-dinon-ki-baat-hai-1000018779"), v("1000018779"));
        assert_eq!(kind("sonyliv:1000018779"), v("1000018779"));
        assert_eq!(kind("https://www.sonyliv.com/shows/adaalat-1700000091"), Some(Kind::Series("1700000091".into())));
        assert_eq!(kind("https://www.sonyliv.com/shows/beyhadh-1700000007/"), Some(Kind::Series("1700000007".into())));
        assert_eq!(kind("https://www.sonyliv.com/"), None);
    }
}
