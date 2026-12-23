//! CBC player videos (`cbc.ca/player/play/video/<id>`, `cbc.ca/player/play/<id>`,
//! `cbc.ca/i/caffeine/syndicate/?mediaId=<id>`): the clip's data in the player page's initial state, and its
//! streams from Radio-Canada's media validation service (a signed HLS manifest, and the MP4 next to its best
//! rendition when CBC keeps one); `cbcplayer:<id>` too. The rest of CBC (articles, player categories, CBC Listen,
//! CBC Gem) is in [`more`].

use crate::extract::util::{date_from_unix, host, jnum, jstr, json_at, path_parts, query_param, url_join};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle, Thumbnail};
use serde_json::Value;

fn video_id(url: &str) -> Option<String> {
    if let Some(id) = url.strip_prefix("cbcplayer:") {
        return (!id.is_empty() && id.chars().all(|c| c.is_ascii_digit() || c == '.')).then(|| id.to_string());
    }
    if host(url) != "cbc.ca" {
        return None;
    }
    let p = path_parts(url);
    let id = match (p.first().map(String::as_str), p.get(1).map(String::as_str)) {
        (Some("player"), Some("play")) => match p.get(2).map(String::as_str) {
            Some("video" | "audio") => p.get(3)?.clone(),
            Some(id) => id.to_string(),
            None => return None,
        },
        (Some("i"), Some("caffeine")) => query_param(url, "mediaId")?,
        _ => return None,
    };
    (!id.is_empty() && id.chars().all(|c| c.is_ascii_digit() || c == '.')).then_some(id)
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some() || more::kind(url).is_some()
}

/// `window.__INITIAL_STATE__ = {...}` with the JavaScript-only `undefined` values made `null`.
fn initial_state(html: &str) -> Option<Value> {
    let start = html.find("window.__INITIAL_STATE__")? + "window.__INITIAL_STATE__".len();
    let tail = &html[start..];
    let end = tail.find("</script>").unwrap_or(tail.len());
    let fixed = crate::extract::util::regex_cached(r"([:\[,])undefined\b").ok()?.replace_all(&tail[..end], "${1}null").into_owned();
    json_at(&fixed, 0)
}

/// The MP4 file CBC sometimes keeps next to the best rendition of an HLS master playlist:
/// `.../hdntl=.../<name>_2500kbps.m3u8` → `.../<name>_2500kbps.mp4`.
/// Returns the file's URL with the rendition's (width, height, kbit/s).
fn mp4_beside_best(master: &str, master_url: &str) -> Option<(String, Option<(u32, u32)>, f64)> {
    let lines: Vec<&str> = master.lines().collect();
    let bw = crate::extract::util::regex_cached(r"BANDWIDTH=(\d+)").ok()?;
    let res = crate::extract::util::regex_cached(r"RESOLUTION=(\d+)x(\d+)").ok()?;
    let mut best: Option<(u64, String, Option<(u32, u32)>)> = None;
    for (i, l) in lines.iter().enumerate() {
        let (Some(c), Some(next)) = (bw.captures(l).filter(|_| l.starts_with("#EXT-X-STREAM-INF")), lines.get(i + 1)) else { continue };
        let b: u64 = c[1].parse().unwrap_or(0);
        let wh = res.captures(l).and_then(|r| Some((r[1].parse().ok()?, r[2].parse().ok()?)));
        if best.as_ref().is_none_or(|(bb, _, _)| b > *bb) {
            best = Some((b, url_join(master_url, next.trim()), wh));
        }
    }
    let (b, variant, wh) = best?;
    let at = variant.find("hdntl=")?;
    let base = &variant[..at];
    if base.contains("/live/") {
        return None;
    }
    let name = variant.split(['?', '#']).next()?.rsplit('/').next()?;
    let stem = name.strip_suffix(".m3u8")?;
    Some((format!("{base}{stem}.mp4"), wh, b as f64 / 1000.0))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if video_id(url).is_none() {
        if let Some(k) = more::kind(url) {
            return more::extract(http, url, k).await;
        }
    }
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let page_url = format!("https://www.cbc.ca/player/play/{id}");
    let (_, html) = http.get_text(&page_url, &[]).await?;
    let state = initial_state(&html).ok_or_else(|| ExtractError::parse("CBC: no player data in the page"))?;
    let clip = &state["video"]["currentClip"];
    if !clip.is_object() {
        return Err(ExtractError::unavailable("CBC: no video at this address"));
    }
    let media = &clip["media"];
    if media["hasDRM"].as_bool() == Some(true) {
        return Err(ExtractError::drm("CBC"));
    }
    let live = jstr(media, &["streamType"]).as_deref() == Some("Live");
    let mut formats = Vec::new();
    let mut last_error = None;
    for a in media["assets"].as_array().into_iter().flatten() {
        let (Some(key), Some(kind)) = (jstr(a, &["key"]), jstr(a, &["type"])) else { continue };
        if kind != "medianet" || key.contains("subtitlesInManifest=true") && media["assets"].as_array().is_some_and(|l| l.len() > 1) {
            continue;
        }
        let d: Value = http.get_json(&key, &[]).await?;
        let Some(u) = jstr(&d, &["url"]) else {
            last_error = jstr(&d, &["message"]);
            continue;
        };
        let param = |name: &str| {
            d["params"].as_array().into_iter().flatten().find(|p| p["name"].as_str() == Some(name)).and_then(|p| jstr(p, &["value"]))
        };
        let ctype = param("contentType").unwrap_or_default().to_ascii_lowercase();
        if ctype.contains("mpegurl") || u.contains(".m3u8") {
            if !live {
                if let Ok((final_url, master)) = http.get_text(&u, &[]).await {
                    if let Some((mp4, wh, tbr)) = mp4_beside_best(&master, &final_url) {
                        if http.probe(&mp4, &[("Range", "bytes=0-0")]).await.is_ok() {
                            let mut f = Format::http("https-mp4", &mp4, "mp4");
                            f.width = wh.map(|w| w.0);
                            f.height = wh.map(|w| w.1);
                            f.tbr = Some(tbr);
                            // One file with picture and sound; the HLS ladder keeps its sound apart (MPEG-TS video
                            // plus raw AAC), which dx can't join.
                            f.preference = Some(1);
                            formats.push(f);
                        }
                    }
                }
            }
            formats.push(Format::hls("hls", &u));
        } else {
            let ext = crate::extract::util::mime_ext(&format!("video/{ctype}")).unwrap_or("mp4");
            let mut f = Format::http(ext, &u, ext);
            if param("mediaType").as_deref() == Some("audio") {
                f = f.audio_only(ext);
            }
            formats.push(f);
        }
    }
    if formats.is_empty() {
        let msg = last_error.unwrap_or_else(|| "no streams for this video".into());
        if msg.to_ascii_lowercase().contains("geo") || msg.to_ascii_lowercase().contains("canada") {
            return Err(ExtractError::new("GEO_BLOCKED", format!("CBC: {msg} (try --proxy)")));
        }
        return Err(ExtractError::unavailable(format!("CBC: {msg}")));
    }
    let mut subtitles: std::collections::BTreeMap<String, Vec<Subtitle>> = std::collections::BTreeMap::new();
    for t in media["textTracks"].as_array().into_iter().flatten() {
        let Some(src) = jstr(t, &["src"]) else { continue };
        let ext = if src.contains(".vtt") { "vtt" } else if src.contains(".srt") { "srt" } else { "vtt" };
        subtitles.entry(jstr(t, &["language"]).unwrap_or_else(|| "und".into())).or_default().push(Subtitle { url: src, ext: ext.into(), name: jstr(t, &["label"]) });
    }
    let ts = jnum(clip, &["publishedAt"]).map(|ms| (ms / 1000.0) as i64);
    let thumb = jstr(clip, &["image", "url"]).map(|u| u.split('?').next().unwrap_or(&u).to_string());
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(clip, &["title"]).unwrap_or(id.clone()),
        extractor: "cbc".into(),
        webpage_url: page_url,
        description: jstr(clip, &["description"]).map(|d| d.trim().to_string()),
        channel: jstr(clip, &["showName"]),
        duration: if live { None } else { jnum(media, &["duration"]) },
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        is_live: Some(live),
        tags: clip["tags"].as_array().into_iter().flatten().filter_map(|t| jstr(t, &["name"])).collect(),
        thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), width: None, height: None }).collect(),
        thumbnail: thumb,
        formats,
        subtitles,
        ..Default::default()
    }))
}

/// The rest of CBC: news articles (`cbc.ca/<section>/.../<slug>`: their player videos), player category pages
/// (`cbc.ca/player/<category...>`), CBC Listen clips (`cbc.ca/listen/{cbc-podcasts,live-radio}/.../<id>`), and CBC
/// Gem (`gem.cbc.ca`: episodes `<show>/s01e01`, seasons `<show>/s01`, shows `<show>`, Olympics replays, live
/// streams `live/<n>`, `live-event/<n>`; Canada only, answered GEO_BLOCKED elsewhere; members-only media answers
/// LOGIN_REQUIRED).
mod more {
    use crate::extract::util::{date_from_unix, jnum, jstr, meta, unix_from_iso, url_join};
    use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
    use serde_json::Value;

    #[derive(Debug, PartialEq)]
    pub enum Kind {
        Article(String),
        PlayerPlaylist(String),
        Listen(String),
        GemEpisode(String),
        GemSeason(String, String, u32),
        GemContent(String),
        GemOlympics(String, String),
        GemLive(String),
    }

    fn c(re: &str, url: &str) -> Option<Vec<String>> {
        let caps = crate::extract::util::regex_cached(re).ok()?.captures(url)?;
        Some((1..caps.len()).map(|i| caps.get(i).map(|m| m.as_str().to_string()).unwrap_or_default()).collect())
    }

    pub fn kind(url: &str) -> Option<Kind> {
        if let Some(v) = c(r"^https?://gem\.cbc\.ca/live(?:-event)?/(\d+)", url) {
            return Some(Kind::GemLive(v[0].clone()));
        }
        if let Some(v) = c(r"^https?://gem\.cbc\.ca/((?:[0-9a-z]+-)+[0-9]{5,})/s01e([0-9]{5,})", url) {
            return Some(Kind::GemOlympics(v[0].clone(), v[1].clone()));
        }
        if let Some(v) = c(r"^https?://gem\.cbc\.ca/(?:media/)?([0-9a-z-]+/s[0-9]+[a-z][0-9]{2,4})/?(?:[?#]|$)", url) {
            return Some(Kind::GemEpisode(v[0].clone()));
        }
        if let Some(v) = c(r"^https?://gem\.cbc\.ca/(?:media/)?(([0-9a-z-]+)/s([0-9]+))/?(?:[?#]|$)", url) {
            return Some(Kind::GemSeason(v[0].clone(), v[1].clone(), v[2].parse().ok()?));
        }
        if let Some(v) = c(r"^https?://gem\.cbc\.ca/([0-9a-z-]+)/?(?:[?#]|$)", url) {
            return (v[0] != "live" && v[0] != "media").then(|| Kind::GemContent(v[0].clone()));
        }
        if let Some(v) = c(r"^https?://(?:www\.)?cbc\.ca/listen/(?:cbc-podcasts|live-radio)/[\w-]+/[\w-]+/(\d+)", url) {
            return Some(Kind::Listen(v[0].clone()));
        }
        if let Some(v) = c(r"^https?://(?:www\.)?cbc\.ca/player/([^?#]+)", url) {
            return (!v[0].starts_with("play/")).then(|| Kind::PlayerPlaylist(v[0].clone()));
        }
        // yt-dlp's CBCIE: any other page below a section (`cbc.ca/news/canada/<slug>`).
        let v = c(r"^https?://(?:www\.)?cbc\.ca/((?:[^/?#]+/)+)([^/?#]+)", url)?;
        let first = v[0].split('/').next().unwrap_or("");
        (!matches!(first, "player" | "listen" | "i")).then(|| Kind::Article(v[1].clone()))
    }

    pub async fn extract(http: &Http, url: &str, k: Kind) -> Result<Extracted> {
        match k {
            Kind::Article(id) => article(http, url, &id).await,
            Kind::PlayerPlaylist(id) => player_playlist(http, url, &id).await,
            Kind::Listen(id) => listen(http, url, &id).await,
            Kind::GemEpisode(id) => gem_episode(http, &id).await,
            Kind::GemSeason(id, show, n) => gem_season(http, &id, &show, n).await,
            Kind::GemContent(id) => gem_content(http, url, &id).await,
            Kind::GemOlympics(id, media) => gem_olympics(http, &id, &media).await,
            Kind::GemLive(id) => gem_live(http, url, &id).await,
        }
    }

    async fn article(http: &Http, url: &str, id: &str) -> Result<Extracted> {
        let (_, page) = http.get_text(url, &[]).await?;
        let title = meta(&page, &["og:title", "twitter:title"]).or_else(|| crate::extract::util::html_title(&page)).unwrap_or_else(|| id.to_string());
        let title = crate::extract::util::regex_cached(r"^(.+?)(?:\s*[|–-]\s*CBC.*)?$").ok().and_then(|r| r.captures(&title).map(|c| c[1].to_string())).unwrap_or(title);
        let mut ids: Vec<String> = Vec::new();
        for re in [r#"<iframe[^>]+src="[^"]+?mediaId=(\d+)""#, r#"<div[^>]+\bid=["']player-(\d+)"#, r#"guid["']\s*:\s*["'](\d+)"#] {
            ids.extend(crate::extract::util::regex_cached(re).expect("re").captures_iter(&page).map(|c| c[1].to_string()));
        }
        if let Some(state) = super::initial_state(&page) {
            for b in state["detail"]["content"]["body"].as_array().into_iter().flatten() {
                for x in b["content"].as_array().into_iter().flatten() {
                    if jstr(x, &["type"]).as_deref() == Some("polopoly_media") {
                        ids.extend(jstr(x, &["content", "sourceId"]));
                    }
                }
            }
            // A video page's own id is its media id (a story's is not).
            if jstr(&state, &["app", "contentType"]).as_deref() != Some("story") {
                ids.extend(jstr(&state, &["app", "contentId"]).filter(|i| i.chars().all(|c| c.is_ascii_digit() || c == '.')));
            }
        }
        let mut seen = std::collections::HashSet::new();
        ids.retain(|i| seen.insert(i.clone()));
        if ids.is_empty() {
            return Err(ExtractError::unavailable("CBC: no video in this page"));
        }
        Ok(Extracted::Playlist(Playlist {
            id: id.to_string(),
            title: title.trim().to_string(),
            extractor: "cbc.ca".into(),
            webpage_url: url.to_string(),
            entries: ids.into_iter().map(|i| Entry { url: format!("https://www.cbc.ca/player/play/{i}"), id: Some(i), ..Default::default() }).collect(),
            ..Default::default()
        }))
    }

    async fn player_playlist(http: &Http, url: &str, id: &str) -> Result<Extracted> {
        let pid = url::form_urlencoded::parse(format!("x={}", id.trim_end_matches('/')).as_bytes()).next().map(|(_, v)| v.to_lowercase()).unwrap_or_default();
        let (_, page) = http.get_text(url, &[]).await?;
        let state = super::initial_state(&page).ok_or_else(|| ExtractError::parse("CBC: no player data in the page"))?;
        let cats = state["video"]["clipsByCategory"].as_object().cloned().unwrap_or_default();
        let items = cats.iter().find(|(k, _)| k.to_lowercase() == pid).map(|(_, v)| v["items"].clone()).unwrap_or_default();
        let entries: Vec<Entry> = items
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|i| {
                let vid = jstr(i, &["id"])?;
                Some(Entry { url: format!("https://www.cbc.ca/player/play/{vid}"), id: Some(vid), title: jstr(i, &["title"]), ..Default::default() })
            })
            .collect();
        if entries.is_empty() {
            return Err(ExtractError::unavailable("CBC: this player category lists no video (no longer available)"));
        }
        Ok(Extracted::Playlist(Playlist { id: pid.clone(), title: pid, extractor: "cbc.ca:player:playlist".into(), webpage_url: url.to_string(), entries, ..Default::default() }))
    }

    async fn listen(http: &Http, url: &str, id: &str) -> Result<Extracted> {
        let v = http.get_json(&format!("https://www.cbc.ca/listen/api/v1/clips/{id}"), &[]).await.unwrap_or_default();
        let mut d = v["data"].clone();
        if !d.is_object() {
            // The page's preloaded state lists the episodes too.
            let (_, page) = http.get_text(url, &[]).await?;
            let state = crate::extract::util::json_after(&page, "window.__PRELOADED_STATE__ =")
                .or_else(|| crate::extract::util::json_after(&page, "window.__PRELOADED_STATE__="))
                .unwrap_or_default();
            let mut found = Value::Null;
            for key in ["podcastDetailData", "showDetailData"] {
                if let Some(m) = state[key].as_object() {
                    for show in m.values() {
                        if let Some(e) = show["episodes"].as_array().and_then(|a| a.iter().find(|e| jstr(e, &["clipID"]).as_deref() == Some(id))) {
                            found = e.clone();
                        }
                    }
                }
            }
            d = found;
        }
        let src = jstr(&d, &["src"]).or_else(|| jstr(&d, &["url"])).ok_or_else(|| ExtractError::unavailable("CBC Listen: episode not found"))?;
        let ext = crate::extract::util::url_ext(&src).unwrap_or_else(|| "mp3".into());
        let mut f = Format::http(&ext, &src, &ext);
        f.vcodec = Some("none".into());
        let ts = jnum(&d, &["airdate"]).map(|t| (t / 1000.0) as i64).or_else(|| jnum(&d, &["releasedAt"]).map(|t| (t / 1000.0) as i64));
        Ok(Extracted::Video(Media {
            id: id.to_string(),
            title: jstr(&d, &["title"]).unwrap_or_else(|| id.to_string()),
            extractor: "cbc.ca:listen".into(),
            webpage_url: url.to_string(),
            description: jstr(&d, &["description"]).map(|s| s.trim().to_string()),
            duration: jnum(&d, &["duration"]),
            timestamp: ts,
            upload_date: ts.map(date_from_unix),
            formats: vec![f],
            ..Default::default()
        }))
    }

    fn now() -> i64 {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
    }

    async fn show_api(http: &Http, id: &str) -> Result<Value> {
        http.get_json(&format!("https://services.radio-canada.ca/ott/catalog/v2/gem/show/{id}?device=web"), &[])
            .await
            .map_err(|e| if e.code == "NOT_FOUND" { ExtractError::unavailable(format!("CBC Gem: {id} not found")) } else { e })
    }

    /// Every lineup item of a show answer.
    fn items(show: &Value) -> Vec<Value> {
        let mut out = Vec::new();
        for c in show["content"].as_array().into_iter().flatten() {
            for l in c["lineups"].as_array().into_iter().flatten() {
                out.extend(l["items"].as_array().cloned().unwrap_or_default());
            }
        }
        out
    }

    /// The HLS link of a Radio-Canada media id (`app` "gem" or "medianetlive").
    async fn media_url(http: &Http, media: &str, app: &str) -> Result<String> {
        let api = format!(
            "https://services.radio-canada.ca/media/validation/v2/?appCode={app}&connectionType=hd&deviceType=ipad&multibitrate=true&output=json&tech=hls&manifestVersion=2&manifestType=desktop&idMedia={media}"
        );
        let (_, d) = http.get_json_status(&api, &[]).await?;
        let code = d["errorCode"].as_i64().unwrap_or(0);
        let msg = jstr(&d, &["message"]).unwrap_or_default();
        match code {
            0 => jstr(&d, &["url"]).ok_or_else(|| ExtractError::unavailable("CBC Gem gave no stream")),
            1 => Err(ExtractError::new("GEO_BLOCKED", format!("CBC Gem: available in Canada only ({msg})"))),
            35 => Err(ExtractError::login("CBC Gem: this video needs a signed-in CBC Gem account")),
            _ => Err(ExtractError::unavailable(format!("CBC Gem said: {code} - {msg}"))),
        }
    }

    fn item_media(id: &str, item: &Value, hls: String, extractor: &str) -> Media {
        let raw = jstr(item, &["title"]).unwrap_or_else(|| id.to_string());
        // "1. Smoke Signals" → "Smoke Signals".
        let title = crate::extract::util::regex_cached(r"^\d+\. (.+)$").ok().and_then(|r| r.captures(&raw).map(|c| c[1].to_string())).unwrap_or(raw);
        let ts = jstr(item, &["metadata", "availabilityDate"]).and_then(|t| unix_from_iso(&t));
        Media {
            id: id.to_string(),
            title,
            extractor: extractor.into(),
            webpage_url: format!("https://gem.cbc.ca/{id}"),
            description: jstr(item, &["description"]),
            thumbnail: jstr(item, &["images", "card", "url"]).map(|u| u.split('?').next().unwrap_or(&u).to_string()),
            duration: jnum(item, &["metadata", "duration"]),
            timestamp: ts,
            upload_date: ts.map(date_from_unix),
            formats: vec![Format::hls("hls", &hls)],
            ..Default::default()
        }
    }

    async fn gem_episode(http: &Http, id: &str) -> Result<Extracted> {
        let show = show_api(http, id).await?;
        let item = items(&show).into_iter().find(|i| jstr(i, &["url"]).as_deref() == Some(id)).ok_or_else(|| ExtractError::unavailable("CBC Gem: episode not found"))?;
        let media = jstr(&item, &["idMedia"]).ok_or_else(|| ExtractError::unavailable("CBC Gem: no media id"))?;
        let hls = media_url(http, &media, "gem").await?;
        let mut m = item_media(id, &item, hls, "gem.cbc.ca");
        if let Some(s) = jstr(&show, &["title"]) {
            m.title = format!("{s} - {}", m.title);
        }
        Ok(Extracted::Video(m))
    }

    async fn gem_season(http: &Http, id: &str, show_id: &str, n: u32) -> Result<Extracted> {
        let show = show_api(http, show_id).await?;
        let lineup = show["content"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|c| c["lineups"].as_array().cloned().unwrap_or_default())
            .find(|l| l["seasonNumber"].as_u64() == Some(n as u64))
            .ok_or_else(|| ExtractError::unavailable(format!("CBC Gem: season {n} not found")))?;
        let entries = lineup["items"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|e| {
                let u = jstr(e, &["url"])?;
                Some(Entry { url: format!("https://gem.cbc.ca/media/{u}"), id: Some(u), title: jstr(e, &["title"]), duration: jnum(e, &["metadata", "duration"]), ..Default::default() })
            })
            .collect();
        let title = [jstr(&show, &["title"]), jstr(&lineup, &["title"])].into_iter().flatten().collect::<Vec<_>>().join(" - ");
        Ok(Extracted::Playlist(Playlist {
            id: id.to_string(),
            title: if title.is_empty() { id.to_string() } else { title },
            extractor: "gem.cbc.ca:playlist".into(),
            webpage_url: format!("https://gem.cbc.ca/{id}"),
            entries,
            ..Default::default()
        }))
    }

    async fn gem_page(http: &Http, url: &str) -> Result<Value> {
        let (_, page) = http.get_text(url, &[]).await?;
        let m = crate::extract::util::regex_cached(r#"<script[^>]+id=["']__NEXT_DATA__["'][^>]*>"#).ok().and_then(|r| r.find(&page)).ok_or_else(|| ExtractError::parse("CBC Gem: no page data"))?;
        let nd = crate::extract::util::json_at(&page, m.end()).ok_or_else(|| ExtractError::parse("CBC Gem: no page data"))?;
        Ok(nd["props"]["pageProps"]["data"].clone())
    }

    async fn gem_content(http: &Http, url: &str, id: &str) -> Result<Extracted> {
        let data = gem_page(http, url).await?;
        if jstr(&data, &["contentType"]).as_deref() == Some("Standalone") {
            let next = jstr(&data, &["header", "cta", "media", "url"]).map(|u| url_join("https://gem.cbc.ca/", &u));
            if let Some(n) = next.filter(|n| matches!(kind(n), Some(Kind::GemOlympics(..)))) {
                return Ok(Extracted::Url { url: n });
            }
            return Ok(Extracted::Url { url: format!("https://gem.cbc.ca/{id}/s01e01") });
        }
        let mut entries = Vec::new();
        for c in data["content"].as_array().into_iter().flatten() {
            for l in c["lineups"].as_array().into_iter().flatten() {
                let Some(u) = jstr(l, &["url"]) else { continue };
                let full = url_join("https://gem.cbc.ca/", &u);
                if matches!(kind(&full), Some(Kind::GemSeason(..))) {
                    entries.push(Entry { url: full, id: Some(u), title: jstr(l, &["title"]), ..Default::default() });
                }
            }
        }
        Ok(Extracted::Playlist(Playlist {
            id: id.to_string(),
            title: jstr(&data, &["title"]).unwrap_or_else(|| id.to_string()),
            extractor: "gem.cbc.ca:content".into(),
            webpage_url: url.to_string(),
            entries,
            ..Default::default()
        }))
    }

    async fn gem_olympics(http: &Http, id: &str, media: &str) -> Result<Extracted> {
        let show = show_api(http, id).await?;
        let item = items(&show).into_iter().find(|i| jstr(i, &["formattedIdMedia"]).as_deref() == Some(media)).ok_or_else(|| ExtractError::unavailable("CBC Gem: item not found"))?;
        let start = jstr(&item, &["metadata", "live", "startDate"]).or_else(|| jstr(&item, &["metadata", "replay", "airDate"])).and_then(|t| unix_from_iso(&t));
        let live = jstr(&item, &["type"]).as_deref() == Some("LiveEvent");
        if live && start.is_some_and(|s| s > now()) {
            return Err(ExtractError::unavailable("CBC Gem: this livestream has not yet started"));
        }
        let hls = media_url(http, media, "medianetlive").await?;
        let mut m = item_media(id, &item, hls, "gem.cbc.ca:olympics");
        m.duration = jnum(&item, &["metadata", "replay", "duration"]);
        m.is_live = Some(live);
        m.timestamp = start;
        m.upload_date = start.map(date_from_unix);
        Ok(Extracted::Video(m))
    }

    async fn gem_live(http: &Http, url: &str, id: &str) -> Result<Extracted> {
        let mut info = gem_page(http, url).await?;
        if jstr(&info, &["formattedIdMedia"]).is_none() {
            if jstr(&info, &["event", "key"]).as_deref() == Some(id) {
                info = info["event"].clone();
            } else {
                let mut found = Value::Null;
                let mut groups = vec![info["freeTv"].clone()];
                groups.extend(info["streams"].as_array().cloned().unwrap_or_default());
                for g in groups {
                    if let Some(it) = g["items"].as_array().and_then(|a| a.iter().find(|v| jstr(v, &["key"]).is_some_and(|k| k.split('-').next() == Some(id)))) {
                        found = it.clone();
                        break;
                    }
                }
                info = found;
            }
        }
        let media = jstr(&info, &["formattedIdMedia"]).ok_or_else(|| ExtractError::unavailable("CBC Gem: no stream metadata; this livestream may be offline"))?;
        let live = info["isVodEnabled"] != true;
        let start = jstr(&info, &["airDate"]).and_then(|t| unix_from_iso(&t));
        if live && start.is_some_and(|s| s > now()) {
            return Err(ExtractError::unavailable("CBC Gem: this livestream has not yet started"));
        }
        let hls = media_url(http, &media, "medianetlive").await?;
        Ok(Extracted::Video(Media {
            id: id.to_string(),
            title: jstr(&info, &["title"]).unwrap_or_else(|| id.to_string()),
            extractor: "gem.cbc.ca:live".into(),
            webpage_url: url.to_string(),
            description: jstr(&info, &["description"]),
            thumbnail: jstr(&info, &["images", "card", "url"]),
            timestamp: start,
            upload_date: start.map(date_from_unix),
            is_live: Some(live),
            formats: vec![Format::hls("hls", &hls)],
            ..Default::default()
        }))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn kinds() {
            assert_eq!(kind("https://gem.cbc.ca/media/schitts-creek/s06e01"), Some(Kind::GemEpisode("schitts-creek/s06e01".into())));
            assert_eq!(kind("https://gem.cbc.ca/nadiyas-family-favourites/s01e01"), Some(Kind::GemEpisode("nadiyas-family-favourites/s01e01".into())));
            assert_eq!(kind("https://gem.cbc.ca/schitts-creek/s06"), Some(Kind::GemSeason("schitts-creek/s06".into(), "schitts-creek".into(), 6)));
            assert_eq!(kind("https://gem.cbc.ca/the-tunnel"), Some(Kind::GemContent("the-tunnel".into())));
            assert_eq!(
                kind("https://gem.cbc.ca/ski-jumping-nh-individual-womens-final-30086/s01e30086"),
                Some(Kind::GemOlympics("ski-jumping-nh-individual-womens-final-30086".into(), "30086".into()))
            );
            assert_eq!(kind("https://gem.cbc.ca/live-event/43273"), Some(Kind::GemLive("43273".into())));
            assert_eq!(
                kind("https://www.cbc.ca/listen/cbc-podcasts/1353-the-naked-emperor/episode/16142603-introducing-understood-who-broke-the-internet"),
                Some(Kind::Listen("16142603".into()))
            );
            assert_eq!(kind("https://www.cbc.ca/player/news/Canada/North"), Some(Kind::PlayerPlaylist("news/Canada/North".into())));
            assert_eq!(kind("https://www.cbc.ca/news/canada/some-story-1.6000000"), Some(Kind::Article("some-story-1.6000000".into())));
            assert_eq!(kind("https://www.cbc.ca/player/play/video/9.7468351"), None);
            assert_eq!(kind("https://www.cbc.ca/news"), None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_state_and_mp4() {
        assert_eq!(video_id("https://www.cbc.ca/player/play/video/9.7468351").as_deref(), Some("9.7468351"));
        assert_eq!(video_id("https://www.cbc.ca/player/play/2683190193").as_deref(), Some("2683190193"));
        assert_eq!(video_id("https://www.cbc.ca/i/caffeine/syndicate/?mediaId=2655402169").as_deref(), Some("2655402169"));
        assert_eq!(video_id("https://www.cbc.ca/player/news"), None);
        let s = initial_state(r#"<script>window.__INITIAL_STATE__ = {"page":{"a":undefined,"b":[undefined,1]},"video":{"x":"undefined"}};</script>"#).unwrap();
        assert_eq!(s["page"]["a"], Value::Null);
        assert_eq!(s["video"]["x"], "undefined");
        let master = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=900000\nhdntl=exp=1~hmac=2/a_800kbps.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=3073299\nhdntl=exp=1~hmac=2/a_2500kbps.m3u8\n";
        let (u, _, tbr) = mp4_beside_best(master, "https://cbchls.akamaized.net/delivery/news/x/master.m3u8?hdnts=1").unwrap();
        assert_eq!((u.as_str(), tbr), ("https://cbchls.akamaized.net/delivery/news/x/a_2500kbps.mp4", 3073.299));
    }
}
