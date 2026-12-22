//! MLB.com, as yt-dlp's mlb.py reads it:
//! - Clips by content id (`mlb.com/<team>/video/<slug>/c-<id>`, the old `shared/video/embed/embed.html?content_id=<id>`
//!   and `.../play.jsp?content_id=<id>` links): the content API's JSON (MLBIE).
//! - Clips by slug (`mlb.com/[<team>/]video/<slug>`): the `fastball-gateway` GraphQL `mediaPlayback` query
//!   (MLBVideoIE).
//! - News articles (`mlb.com/news/<slug>`): the videos the article's Apollo state lists (MLBArticleIE).
//! - MLB.TV games (`mlb.com/tv/g<game id>`): every broadcast feed of the game through the media gateway (MLBTVIE). That
//!   needs a subscriber's sign-in: dx has no MLB password login, so it reads the session's Okta access token from
//!   `--cookies` (a cookie named `access_token` or `okta-access-token` for mlb.com); without one it answers
//!   LOGIN_REQUIRED.

use super::common::{cookie, iso_ts};
use crate::extract::util::{date_from_unix, enc, host, jnum, jstr, parse_duration, path_parts, query_param, url_ext};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle, Thumbnail};
use regex::Regex;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::OnceLock;

#[derive(Debug, PartialEq)]
enum Kind {
    Content(String),
    Video(String),
    Tv(String),
    Article(String),
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn kind(url: &str) -> Option<Kind> {
    let h = host(url);
    if h != "mlb.com" && !h.ends_with(".mlb.com") {
        return None;
    }
    let p = path_parts(url);
    let s: Vec<&str> = p.iter().map(String::as_str).collect();
    let digits = |x: &str| !x.is_empty() && x.bytes().all(|b| b.is_ascii_digit());
    // MLBIE: `.../video/<slug>/c-<id>` and the old embed/player pages with `content_id`.
    if let Some(i) = s.iter().position(|x| *x == "video") {
        if let [_, c, ..] = &s[i + 1..] {
            if let Some(id) = c.strip_prefix("c-").filter(|id| digits(id)) {
                return Some(Kind::Content(id.to_string()));
            }
        }
    }
    let last = s.last().copied().unwrap_or("");
    let old_page = (s.len() >= 3 && s[..3] == ["shared", "video", "embed"] && matches!(last, "embed.html" | "m-internal-embed.html"))
        || (s.len() >= 2 && matches!(last, "play.jsp" | "index.jsp"));
    if old_page {
        return query_param(url, "content_id").filter(|id| digits(id)).map(Kind::Content);
    }
    if h == "mlb.com" {
        match s.as_slice() {
            ["tv", g, ..] if g.len() == 7 && g.starts_with('g') && digits(&g[1..]) => return Some(Kind::Tv(g[1..].to_string())),
            ["news", slug] => return Some(Kind::Article(slug.to_string())),
            _ => {}
        }
        // MLBVideoIE: `[.../]video/<slug>` as the last segment.
        if s.len() >= 2 && s[s.len() - 2] == "video" && !last.is_empty() {
            return Some(Kind::Video(last.to_string()));
        }
    }
    None
}

/// Formats from a feed's `playbacks` (HLS and MP4 renditions; RTSP and other non-HTTP ones left out).
fn playback_formats(feed: &Value) -> Vec<Format> {
    static NAME: OnceLock<Regex> = OnceLock::new();
    static URL: OnceLock<Regex> = OnceLock::new();
    let name_re = NAME.get_or_init(|| Regex::new(r"_(\d+)K_(\d+)X(\d+)").unwrap());
    let url_re = URL.get_or_init(|| Regex::new(r"_(\d+)x(\d+)_(\d+)_(\d+)K\.mp4").unwrap());
    let mut out = Vec::new();
    for p in feed["playbacks"].as_array().into_iter().flatten() {
        let Some(u) = jstr(p, &["url"]).filter(|u| u.starts_with("http")) else { continue };
        let name = jstr(p, &["name"]).unwrap_or_else(|| "http".into());
        let ext = url_ext(&u).unwrap_or_default();
        if ext == "m3u8" {
            out.push(Format::hls(&name, &u));
            continue;
        }
        let mut f = Format::http(&name, &u, if ext.is_empty() { "mp4" } else { &ext });
        if let Some(c) = name_re.captures(&name) {
            f.tbr = c[1].parse().ok();
            f.width = c[2].parse().ok();
            f.height = c[3].parse().ok();
        }
        if let Some(c) = url_re.captures(&u) {
            f.width = c[1].parse().ok();
            f.height = c[2].parse().ok();
            f.fps = c[3].parse().ok();
            f.tbr = c[4].parse().ok();
        }
        out.push(f);
    }
    out
}

fn clip_media(video: &Value, feed: &Value, ts_key: &str, captions: Vec<String>, url: &str) -> Result<Extracted> {
    let id = jstr(video, &["id"]).ok_or_else(|| ExtractError::unavailable("MLB: video not found"))?;
    let formats = playback_formats(feed);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("MLB: this video has no playable rendition"));
    }
    let lang = jstr(video, &["language"]).unwrap_or_else(|| "EN".into()).to_lowercase();
    let mut subtitles = BTreeMap::new();
    if !captions.is_empty() {
        subtitles.insert(
            lang,
            captions.into_iter().map(|u| Subtitle { ext: url_ext(&u).unwrap_or_else(|| "vtt".into()), url: u, name: None }).collect::<Vec<_>>(),
        );
    }
    let thumbs: Vec<Thumbnail> = feed
        .pointer("/image/cuts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|c| {
            Some(Thumbnail { url: jstr(c, &["src"])?, width: jnum(c, &["width"]).map(|x| x as u32), height: jnum(c, &["height"]).map(|x| x as u32) })
        })
        .collect();
    let ts = jstr(video, &[ts_key]).and_then(|t| iso_ts(&t));
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(video, &["title"]).unwrap_or(id),
        extractor: "MLB".into(),
        webpage_url: url.to_string(),
        description: jstr(video, &["description"]),
        duration: jstr(feed, &["duration"]).and_then(|d| parse_duration(&d)),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnail: thumbs.last().map(|t| t.url.clone()),
        thumbnails: thumbs,
        formats,
        subtitles,
        ..Default::default()
    }))
}

const PLAYBACK_QUERY: &str = r#"{ mediaPlayback(ids: "ID") { description feeds(types: CMS) { closedCaptions duration image { cuts { width height src } } playbacks { name url } } id timestamp title } }"#;

async fn video_by_slug(http: &Http, slug: &str, url: &str) -> Result<Extracted> {
    let q = PLAYBACK_QUERY.replace("ID", &slug.replace('"', ""));
    let d = http.get_json(&format!("https://fastball-gateway.mlb.com/graphql?query={}", enc(&q)), &[]).await?;
    let v = d.pointer("/data/mediaPlayback/0").ok_or_else(|| ExtractError::unavailable(format!("MLB: no video {slug}")))?;
    let feed = v.pointer("/feeds/0").cloned().unwrap_or_default();
    let cc = feed["closedCaptions"].as_array().into_iter().flatten().filter_map(|c| c.as_str().map(str::to_string)).collect();
    clip_media(v, &feed, "timestamp", cc, url)
}

/// A random v4 UUID (the device id MLB's web app makes up).
fn uuid4() -> String {
    let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let mut x = (seed as u64) ^ 0x9e37_79b9_7f4a_7c15 ^ ((std::process::id() as u64) << 17);
    let mut b = [0u8; 16];
    for byte in b.iter_mut() {
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        *byte = (x.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 56) as u8;
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
}

const APP_VERSION: &str = "7.8.2";
const INIT_SESSION: &str = "mutation initSession($device: InitSessionInput!, $clientType: ClientType!, $experience: ExperienceTypeInput) { initSession(device: $device, clientType: $clientType, experience: $experience) { deviceId sessionId entitlements { code } location { countryCode regionName zipCode latitude longitude } clientExperience features } }";
const INIT_PLAYBACK: &str = "mutation initPlaybackSession($adCapabilities: [AdExperienceType] $mediaId: String! $deviceId: String! $sessionId: String! $quality: PlaybackQuality) { initPlaybackSession(adCapabilities: $adCapabilities mediaId: $mediaId deviceId: $deviceId sessionId: $sessionId quality: $quality) { playbackSessionId playback { url token expiration cdn } } }";

/// The game title yt-dlp builds: `<date> - <away> @ <home>`.
fn game_title(game: &Value) -> String {
    let teams: Vec<String> = ["away", "home"].iter().filter_map(|s| jstr(game, &["teams", s, "team", "name"])).collect();
    [jstr(game, &["officialDate"]), (!teams.is_empty()).then(|| teams.join(" @ "))].into_iter().flatten().collect::<Vec<_>>().join(" - ")
}

async fn tv_game(http: &Http, game_id: &str, url: &str) -> Result<Extracted> {
    let sched = http
        .get_json(&format!("https://statsapi.mlb.com/api/v1/schedule?gamePk={game_id}&hydrate=broadcasts(all),statusFlags"), &[])
        .await?;
    let game = sched["dates"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|d| d["games"].as_array().into_iter().flatten())
        .find(|g| jstr(g, &["gamePk"]).as_deref() == Some(game_id) && g.get("rescheduleDate").is_none_or(Value::is_null))
        .cloned()
        .ok_or_else(|| ExtractError::unavailable(format!("MLB.TV: no game {game_id}")))?;
    let token = cookie(http, "https://www.mlb.com/", "access_token")
        .or_else(|| cookie(http, "https://www.mlb.com/", "okta-access-token"))
        .ok_or_else(|| ExtractError::login("MLB.TV games need a subscriber's sign-in: pass --cookies holding the mlb.com session's access_token"))?;
    let auth = format!("Bearer {token}");
    let h = [("Authorization", auth.as_str()), ("Accept", "application/json"), ("x-client-name", "WEB"), ("x-client-version", APP_VERSION)];
    let gw = "https://media-gateway.mlb.com/graphql";
    let device = uuid4();
    let s = http
        .post_json(
            gw,
            &json!({"operationName": "initSession", "query": INIT_SESSION, "variables": {"device": {"appVersion": APP_VERSION, "deviceFamily": "desktop",
                "knownDeviceId": device, "languagePreference": "ENGLISH", "manufacturer": "", "model": "", "os": "", "osVersion": ""}, "clientType": "WEB"}}),
            &h,
        )
        .await
        .map_err(|e| if e.code == "HTTP_FORBIDDEN" { ExtractError::login("MLB.TV refused the session's access token (expired? sign in again and re-export cookies)") } else { e })?;
    let session = jstr(&s, &["data", "initSession", "sessionId"]).ok_or_else(|| ExtractError::login("MLB.TV gave no session for this access token"))?;
    let mut formats = Vec::new();
    let mut errors = Vec::new();
    let mut live = false;
    for b in game["broadcasts"].as_array().into_iter().flatten() {
        let (Some(media_id), Some(state)) = (jstr(b, &["mediaId"]), jstr(b, &["mediaState", "mediaStateCode"])) else { continue };
        if state == "MEDIA_OFF" {
            continue;
        }
        live |= state == "MEDIA_ON";
        let feed = jstr(b, &["homeAway"]).map(|f| {
            let mut c = f.chars();
            c.next().map(|x| x.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
        });
        let medium = jstr(b, &["type"]);
        let lang = jstr(b, &["language"]).map(|l| l.to_lowercase());
        let fid = [feed.clone(), medium.clone(), lang.clone()].into_iter().flatten().collect::<Vec<_>>().join("-");
        let r = http
            .post_json(
                gw,
                &json!({"operationName": "initPlaybackSession", "query": INIT_PLAYBACK, "variables": {"adCapabilities": ["GOOGLE_STANDALONE_AD_PODS"],
                    "deviceId": device, "mediaId": media_id, "quality": "PLACEHOLDER", "sessionId": session}}),
                &h,
            )
            .await
            .unwrap_or_default();
        let pb = r.pointer("/data/initPlaybackSession/playback").cloned().unwrap_or_default();
        match (jstr(&pb, &["url"]), jstr(&pb, &["token"])) {
            (Some(u), Some(_)) => {
                let mut f = Format::hls(&fid, &u);
                f.language = lang;
                f.format_note = Some([feed, medium].into_iter().flatten().collect::<Vec<_>>().join(" "));
                formats.push(f);
            }
            _ => errors.extend(r["errors"].as_array().into_iter().flatten().filter_map(|e| jstr(e, &["message"]))),
        }
    }
    if formats.is_empty() {
        let why = if errors.is_empty() { "no broadcast of this game is available".to_string() } else { errors.join("; ") };
        return Err(ExtractError::unavailable(format!("MLB.TV: {why}")));
    }
    let ts = jstr(&game, &["gameDate"]).and_then(|t| iso_ts(&t));
    Ok(Extracted::Video(Media {
        id: game_id.to_string(),
        title: game_title(&game),
        extractor: "MLBTV".into(),
        webpage_url: url.to_string(),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        is_live: Some(live),
        formats,
        ..Default::default()
    }))
}

/// The article's Apollo cache record (`getArticle(...)`).
fn article_record(html: &str) -> Option<Value> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"(?s)<script[^>]*id="initial-data"[^>]*>(.*?)</script>"#).unwrap());
    let state: Value = match re.captures(html) {
        Some(c) => serde_json::from_str(&c[1]).ok()?,
        None => crate::extract::util::json_after(html, "window.initState =")?,
    };
    state.pointer("/apolloCache/ROOT_QUERY")?.as_object()?.iter().find(|(k, _)| k.starts_with("getArticle")).map(|(_, v)| v.clone())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Content(id) => {
            let v = http.get_json(&format!("https://content.mlb.com/mlb/item/id/v1/{id}/details/web-v1.json"), &[]).await.map_err(|e| match e.code {
                "NOT_FOUND" => ExtractError::unavailable(format!("MLB: no video {id}")),
                _ => e,
            })?;
            let cc = v["keywordsAll"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|k| jstr(k, &["type"]).is_some_and(|t| t.starts_with("closed_captions_location_")))
                .filter_map(|k| jstr(k, &["value"]))
                .collect();
            clip_media(&v, &v, "date", cc, url)
        }
        Kind::Video(slug) => video_by_slug(http, &slug, url).await,
        Kind::Tv(game) => tv_game(http, &game, url).await,
        Kind::Article(slug) => {
            let (_, html) = http.get_text(url, &[]).await?;
            let a = article_record(&html).ok_or_else(|| ExtractError::parse("MLB: no article data on the page"))?;
            let entries = a["parts"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|p| p["__typename"] == "Video" || p["type"] == "video")
                .filter_map(|p| {
                    let s = jstr(p, &["slug"])?;
                    Some(Entry { url: format!("https://www.mlb.com/video/{s}"), title: jstr(p, &["title"]), ..Default::default() })
                })
                .collect();
            Ok(Extracted::Playlist(Playlist {
                id: jstr(&a, &["translationId"]).unwrap_or(slug),
                title: crate::extract::util::meta(&html, &["og:title"]).or_else(|| jstr(&a, &["headline"])).unwrap_or_default(),
                extractor: "MLBArticle".into(),
                webpage_url: url.to_string(),
                uploader: None,
                entries,
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        let c = |s: &str| Some(Kind::Content(s.into()));
        assert_eq!(kind("https://www.mlb.com/mariners/video/ackleys-spectacular-catch/c-34698933"), c("34698933"));
        assert_eq!(kind("https://www.mlb.com/video/hargrove-homers-off-caldwell/c-1352023483?tid=67793694"), c("1352023483"));
        assert_eq!(kind("http://m.mlb.com/shared/video/embed/embed.html?content_id=35692085&topic_id=6479266&width=400"), c("35692085"));
        assert_eq!(kind("http://mlb.mlb.com/shared/video/embed/m-internal-embed.html?content_id=75609783&property=mlb"), c("75609783"));
        assert_eq!(kind("http://mlb.mlb.com/es/video/play.jsp?content_id=36599553"), c("36599553"));
        assert_eq!(kind("https://www.mlb.com/mariners/video/ackley-s-spectacular-catch-c34698933"), Some(Kind::Video("ackley-s-spectacular-catch-c34698933".into())));
        assert_eq!(kind("https://www.mlb.com/tv/g661581/vee2eff5f-a7df-4c20-bdb4-7b926fa12638"), Some(Kind::Tv("661581".into())));
        assert_eq!(kind("https://www.mlb.com/news/manny-machado-robs-guillermo-heredia-reacts"), Some(Kind::Article("manny-machado-robs-guillermo-heredia-reacts".into())));
        assert_eq!(kind("https://www.mlb.com/schedule"), None);
    }

    #[test]
    fn feeds_and_titles() {
        let v = json!({"id": "34698933", "title": "Ackley's spectacular catch", "date": "2014-07-21T22:10:00-0400", "duration": "00:01:06",
            "playbacks": [{"name": "mp4Avc", "url": "https://x.mlb.com/a_1280x720_59_4000K.mp4"}, {"name": "hlsCloud", "url": "https://x.mlb.com/a.m3u8"},
                          {"name": "FLASH_1200K_640X360", "url": "rtsp://x/a"}]});
        let Ok(Extracted::Video(m)) = clip_media(&v, &v, "date", vec![], "u") else { panic!() };
        assert_eq!(m.formats.len(), 2);
        assert_eq!(m.formats[0].height, Some(720));
        assert_eq!(m.formats[0].tbr, Some(4000.0));
        assert_eq!(m.timestamp, Some(1405995000));
        assert_eq!(m.duration, Some(66.0));
        let g = json!({"officialDate": "2022-07-02", "teams": {"away": {"team": {"name": "St. Louis Cardinals"}}, "home": {"team": {"name": "Philadelphia Phillies"}}}});
        assert_eq!(game_title(&g), "2022-07-02 - St. Louis Cardinals @ Philadelphia Phillies");
        assert_eq!(uuid4().len(), 36);
    }
}
