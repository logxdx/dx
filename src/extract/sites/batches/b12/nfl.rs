//! NFL.com and the 32 club sites: videos and audio (`/videos/<slug>`, `/listen/<slug>`), articles (their embedded
//! players, as a playlist), and NFL+ replays and episodes (`nfl.com/plus/games/<slug>[/<id>]`, `/plus/episodes/<slug>`),
//! which need an NFL+ session passed with `--cookies` (the `glt_*` and `ucid` cookies of `auth-id.nfl.com`).
//! Media is played through NFL's own API (`api.nfl.com/play/v1/asset/<id>`) with an anonymous token.

use super::common::random_uuid;
use crate::extract::sites::feed::clean_html;
use crate::extract::util::{base64_decode, html_unescape, jstr, meta};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use regex::Regex;
use serde_json::{json, Value};
use std::sync::OnceLock;

const HOSTS: &str = r"(?:www\.)?(?:(?:nfl|buffalobills|miamidolphins|patriots|newyorkjets|baltimoreravens|bengals|clevelandbrowns|steelers|houstontexans|colts|jaguars|(?:titansonline|tennesseetitans)|denverbroncos|(?:kc)?chiefs|raiders|chargers|dallascowboys|giants|philadelphiaeagles|(?:redskins|washingtonfootball)|chicagobears|detroitlions|packers|vikings|atlantafalcons|panthers|neworleanssaints|buccaneers|azcardinals|(?:stlouis|the)rams|49ers|seahawks)\.com|[^/]+?\.clubs\.nfl\.com)";
const CLIENT_KEY: &str = "4cFUW6DmwJpzT9L7LrG3qRAcABG5s04g";
const CLIENT_SECRET: &str = "CZuvCL49d9OwfGsR";
const API_KEY: &str = "3_Qa8TkWpIB8ESCBT8tY2TukbVKgO5F6BJVc7N1oComdwFzI7H2L9NOWdm11i_BY9f";

fn rx(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).unwrap())
}
fn video_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    rx(&RE, &format!(r"^https?://{HOSTS}/(?:videos?|listen|audio)/(?P<id>[^/#?&]+)"))
}
fn article_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    rx(&RE, &format!(r"^https?://{HOSTS}/news/(?P<id>[^/#?&]+)"))
}
fn replay_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    rx(&RE, r"^https?://(?:www\.)?nfl\.com/plus/games/(?P<slug>[\w-]+)(?:/(?P<id>\d+))?")
}
fn episode_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    rx(&RE, r"^https?://(?:www\.)?nfl\.com/plus/episodes/(?P<id>[\w-]+)")
}
fn config_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    rx(&RE, r#"<script[^>]+id="[^"]*video-config-[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}[^"]*"[^>]*>\s*(\{.+\});?\s*</script>"#)
}

pub fn matches(url: &str) -> bool {
    video_re().is_match(url) || article_re().is_match(url) || replay_re().is_match(url) || episode_re().is_match(url)
}

/// The video configs a page embeds.
fn configs(page: &str) -> Vec<Value> {
    config_re().captures_iter(page).filter_map(|c| serde_json::from_str(&c[1]).ok()).collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(c) = episode_re().captures(url) {
        let account = account_info(http).await?;
        let tok = token(http, &account).await?;
        let v = http
            .get_json(&format!("https://api.nfl.com/content/v1/videos/episodes/{}", &c["id"]), &[("Authorization", &format!("Bearer {tok}"))])
            .await?;
        let id = jstr(&v, &["mcpPlaybackId"]).ok_or_else(|| ExtractError::unavailable("NFL+: this episode has no video"))?;
        return play(http, &tok, &id, false, url, "nfl.com:plus:episode").await.map(Extracted::Video);
    }
    if let Some(c) = replay_re().captures(url) {
        let account = account_info(http).await?;
        let tok = token(http, &account).await?;
        if let Some(id) = c.name("id") {
            return play(http, &tok, id.as_str(), false, url, "nfl.com:plus:replay").await.map(Extracted::Video);
        }
        let slug = &c["slug"];
        let auth = format!("Bearer {tok}");
        let game = http.get_json(&format!("https://api.nfl.com/football/v2/games/externalId/slug/{slug}?withExternalIds=true"), &[("Authorization", &auth)]).await?;
        let game_id = jstr(&game, &["id"]).ok_or_else(|| ExtractError::unavailable("NFL+: game not found"))?;
        let replays = http.get_json(&format!("https://api.nfl.com/content/v1/videos/replays?gameId={game_id}"), &[("Authorization", &auth)]).await?;
        let base = url.split(['?', '#']).next().unwrap_or(url).trim_end_matches('/');
        let entries = replays["items"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|r| matches!(jstr(r, &["subType"]).as_deref(), Some("full_game" | "full_game_spanish" | "condensed_game" | "all_22")))
            .filter_map(|r| {
                let id = jstr(r, &["mcpPlaybackId"])?;
                Some(Entry { url: format!("{base}/{id}"), title: jstr(r, &["title"]).or(jstr(r, &["subType"])), id: Some(id), ..Default::default() })
            })
            .collect();
        return Ok(Extracted::Playlist(Playlist { id: slug.to_string(), title: slug.to_string(), extractor: "nfl.com:plus:replay".into(), webpage_url: url.into(), entries, ..Default::default() }));
    }
    if let Some(c) = article_re().captures(url) {
        let id = c["id"].to_string();
        let page_url = url.split('#').next().unwrap_or(url);
        let (_, page) = http.get_text(page_url, &[]).await?;
        let cfgs = configs(&page);
        if let Some(n) = url.split_once("#dx-item=").and_then(|(_, n)| n.parse::<usize>().ok()) {
            let cfg = cfgs.get(n).ok_or_else(|| ExtractError::unavailable("NFL: no such video in this article"))?;
            return video_from_config(http, cfg, url).await.map(Extracted::Video);
        }
        static TITLE: OnceLock<Regex> = OnceLock::new();
        let title = rx(&TITLE, r#"(?s)class="[^"]*\bnfl-c-article__title\b[^"]*"[^>]*>(.*?)</"#)
            .captures(&page)
            .map(|c| html_unescape(c[1].trim()))
            .filter(|t| !t.is_empty())
            .or_else(|| meta(&page, &["og:title", "twitter:title"]))
            .unwrap_or_else(|| id.clone());
        let entries = cfgs
            .iter()
            .enumerate()
            .map(|(i, cfg)| {
                let item = &cfg["playlist"][0];
                Entry { url: format!("{page_url}#dx-item={i}"), id: jstr(item, &["mcpID"]).or(jstr(item, &["id"])), title: jstr(item, &["title"]), ..Default::default() }
            })
            .collect();
        return Ok(Extracted::Playlist(Playlist { id, title, extractor: "nfl.com:article".into(), webpage_url: page_url.into(), entries, ..Default::default() }));
    }
    if video_re().is_match(url) {
        let (_, page) = http.get_text(url, &[]).await?;
        let cfg = configs(&page).into_iter().next().ok_or_else(|| ExtractError::unavailable("NFL: no video on this page"))?;
        let mut m = video_from_config(http, &cfg, url).await?;
        if m.description.is_none() {
            m.description = meta(&page, &["og:description", "description"]);
        }
        return Ok(Extracted::Video(m));
    }
    Err(ExtractError::unsupported(url))
}

async fn video_from_config(http: &Http, cfg: &Value, url: &str) -> Result<Media> {
    let is_live = cfg["live"].as_bool().unwrap_or(false);
    let item = &cfg["playlist"][0];
    if let Some(mcp) = jstr(item, &["mcpID"]) {
        let tok = token(http, &Value::Null).await?;
        let mut m = play(http, &tok, &mcp, is_live, url, "nfl.com").await?;
        if let Some(t) = jstr(item, &["title"]) {
            m.title = t;
        }
        m.description = jstr(item, &["description"]).map(|d| clean_html(&d)).filter(|d| !d.is_empty());
        m.thumbnail = jstr(item, &["imageSrc"]).or(jstr(item, &["posterImage"]));
        return Ok(m);
    }
    let id = jstr(item, &["id"]).or(jstr(item, &["entityId"])).ok_or_else(|| ExtractError::parse("NFL: video config without an id"))?;
    let src = jstr(item, &["url"]).ok_or_else(|| ExtractError::unavailable("NFL: no media link"))?;
    let f = if src.contains(".m3u8") {
        Format::hls("hls", &src)
    } else {
        let ext = crate::extract::util::url_ext(&src).unwrap_or_else(|| "mp4".into());
        let f = Format::http(&ext, &src, &ext);
        if item["audio"].as_bool() == Some(true) {
            f.audio_only(if ext == "mp3" { "mp3" } else { "aac" })
        } else {
            f
        }
    };
    Ok(Media {
        id: id.clone(),
        title: jstr(item, &["title"]).unwrap_or(id),
        extractor: "nfl.com".into(),
        webpage_url: url.into(),
        description: jstr(item, &["description"]).map(|d| clean_html(&d)).filter(|d| !d.is_empty()),
        thumbnail: jstr(item, &["imageSrc"]).or(jstr(item, &["posterImage"])),
        is_live: Some(is_live),
        formats: vec![f],
        ..Default::default()
    })
}

/// An access token (anonymous when `account` is null).
async fn token(http: &Http, account: &Value) -> Result<String> {
    let info = r#"{"model":"desktop","version":"Chrome","osName":"Windows","osVersion":"10.0"}"#;
    let mut body = json!({
        "clientKey": CLIENT_KEY,
        "clientSecret": CLIENT_SECRET,
        "deviceId": random_uuid(),
        "deviceInfo": b64(info.as_bytes()),
        "networkType": "other",
        "peacockUUID": "undefined",
    });
    if let (Some(b), Some(a)) = (body.as_object_mut(), account.as_object()) {
        b.extend(a.clone());
    }
    let v = http.post_json("https://api.nfl.com/identity/v3/token", &body, &[]).await?;
    jstr(&v, &["accessToken"]).ok_or_else(|| ExtractError::parse("NFL: no access token"))
}

fn b64(data: &[u8]) -> String {
    const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for ch in data.chunks(3) {
        let n = (ch[0] as u32) << 16 | (*ch.get(1).unwrap_or(&0) as u32) << 8 | *ch.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= ch.len() {
                out.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    debug_assert_eq!(base64_decode(&out).as_deref(), Some(data));
    out
}

/// The NFL+ account of the session in `--cookies` (`auth-id.nfl.com`'s `glt_*` login token).
async fn account_info(http: &Http) -> Result<Value> {
    let cookies = http.cookie_header("https://auth-id.nfl.com/").unwrap_or_default();
    let get = |pred: &dyn Fn(&str) -> bool| {
        cookies.split(';').map(str::trim).find_map(|kv| kv.split_once('=').filter(|(k, _)| pred(k)).map(|(_, v)| v.to_string()))
    };
    let login = get(&|k: &str| k == format!("glt_{API_KEY}") || k.starts_with("glt_"))
        .ok_or_else(|| ExtractError::login("NFL+: this needs an NFL+ subscription; pass --cookies from a signed-in browser (with auth-id.nfl.com's cookies)"))?;
    if get(&|k: &str| k == "ucid").is_none() {
        return Err(ExtractError::login("NFL+: the ucid cookie of auth-id.nfl.com is missing from --cookies; export it with the nfl.com cookies"));
    }
    let build = get(&|k: &str| k == "gig_canary_ver").map(|v| v.split('-').next().unwrap_or("15170").to_string()).unwrap_or_else(|| "15170".into());
    let form = [
        ("include", "profile,data"),
        ("lang", "en"),
        ("APIKey", API_KEY),
        ("sdk", "js_latest"),
        ("login_token", login.as_str()),
        ("authMode", "cookie"),
        ("pageURL", "https://www.nfl.com/"),
        ("sdkBuild", build.as_str()),
        ("format", "json"),
    ];
    let text = http.post_form("https://auth-id.nfl.com/accounts.getAccountInfo", &form, &[]).await?;
    let v: Value = serde_json::from_str(&text).map_err(|_| ExtractError::parse("NFL+: odd account answer"))?;
    match (jstr(&v, &["signatureTimestamp"]), jstr(&v, &["UID"]), jstr(&v, &["UIDSignature"])) {
        (Some(ts), Some(uid), Some(sig)) => Ok(json!({"signatureTimestamp": ts, "uid": uid, "uidSignature": sig})),
        _ => Err(ExtractError::login("NFL+: the session in --cookies was not accepted (signed out or expired)")),
    }
}

async fn play(http: &Http, tok: &str, mcp_id: &str, is_live: bool, url: &str, extractor: &str) -> Result<Media> {
    let r = http
        .client()
        .post(format!("https://api.nfl.com/play/v1/asset/{mcp_id}"))
        .header("User-Agent", &http.user_agent)
        .header("Authorization", format!("Bearer {tok}"))
        .header("Accept", "application/json")
        .header("Content-Type", "application/json")
        .body(json!({"init": true, "live": is_live}).to_string())
        .send()
        .await
        .map_err(|e| ExtractError::new("NETWORK", format!("NFL: {e}")))?;
    let status = r.status().as_u16();
    let v: Value = r.json().await.unwrap_or(Value::Null);
    let access = jstr(&v, &["accessUrl"]).ok_or_else(|| match status {
        401 | 403 => ExtractError::login("NFL: this video needs an NFL+ subscription (pass --cookies)"),
        404 => ExtractError::unavailable("NFL: video not found"),
        _ => ExtractError::unavailable(format!("NFL: no stream for this video ({})", jstr(&v, &["message"]).unwrap_or_else(|| status.to_string()))),
    })?;
    let title = jstr(&v, &["metadata", "event", "def_title"]).or(jstr(&v, &["metadata", "event", "friendlyName"])).unwrap_or_else(|| mcp_id.to_string());
    Ok(Media {
        id: mcp_id.to_string(),
        title,
        extractor: extractor.into(),
        webpage_url: url.into(),
        is_live: Some(is_live),
        formats: vec![Format::hls("hls", &access)],
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert!(video_re().is_match("https://www.nfl.com/videos/baker-mayfield-s-game-changing-plays-from-3-td-game-week-14"));
        assert!(video_re().is_match("https://www.chiefs.com/listen/patrick-mahomes-travis-kelce-react-to-win-over-dolphins-the-breakdown"));
        assert!(video_re().is_match("https://www.buffalobills.com/video/buffalo-bills-military-recognition-week-14"));
        assert!(video_re().is_match("https://www.raiders.com/audio/instant-reactions-raiders-week-14-loss-to-indianapolis-colts-espn-jason-fitz"));
        assert!(video_re().is_match("https://www.therams.com/video/x"));
        assert!(video_re().is_match("https://foo.clubs.nfl.com/video/x"));
        assert!(article_re().is_match("https://www.buffalobills.com/news/the-only-thing-we-ve-earned-is-the-noise-bills-coaches-discuss-handling-rising-e"));
        let c = replay_re().captures("https://www.nfl.com/plus/games/giants-at-vikings-2022-post-1/1572108").unwrap();
        assert_eq!((&c["slug"], c.name("id").map(|m| m.as_str())), ("giants-at-vikings-2022-post-1", Some("1572108")));
        assert!(replay_re().captures("https://www.nfl.com/plus/games/giants-at-patriots-2011-pre-4").unwrap().name("id").is_none());
        assert!(episode_re().is_match("https://www.nfl.com/plus/episodes/kurt-s-qb-insider-conference-championships"));
        assert!(!matches("https://www.nfl.com/scores/"));
        assert!(!matches("https://www.example.com/videos/x"));
    }

    #[test]
    fn page_configs() {
        let page = r#"<script type="application/json" id="video-config-548cd6e0-a315-4269-928e-2511a9f8cf7e">{"live":false,"playlist":[{"mcpID":"899441","title":"T"}]}</script>
            <script type="application/json" id="video-config-11111111-a315-4269-928e-2511a9f8cf7e">{"playlist":[{"id":"8b7c","url":"https://a/b.mp3","audio":true}]}</script>"#;
        let c = configs(page);
        assert_eq!(c.len(), 2);
        assert_eq!(jstr(&c[0]["playlist"][0], &["mcpID"]).as_deref(), Some("899441"));
        assert_eq!(b64(br#"{"a":1}"#), "eyJhIjoxfQ==");
    }
}
