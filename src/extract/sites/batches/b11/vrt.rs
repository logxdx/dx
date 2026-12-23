//! VRT: VRT NWS and Sporza articles (`vrt.be/vrtnws/<lang>/<yyyy>/<mm>/<dd>/<slug>`, `sporza.be/...`), VRT MAX
//! episodes (`vrt.be/vrtmax/a-z/<show>/<season>/<episode>`, formerly `vrtnu`), Dagelijkse Kost recipes and Radio 1
//! articles. Each video's streams come from VRT's media aggregator with a player token the web player gets by
//! sending its player info signed as an HS256 JWT (key and key id from VRT's public player script). VRT MAX mostly
//! needs a VRT account (cookies from a signed-in browser work through `--cookies`) and Belgium; those answer
//! LOGIN_REQUIRED or GEO_BLOCKED.

use super::common::{item_link, jwt_hs256, next_data, search, split_item};
use crate::extract::util::{host, html_unescape, jnum, jstr, meta, path_parts, unix_from_iso, url_ext, date_from_unix};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle};
use regex::Regex;
use serde_json::{json, Value};
use std::collections::BTreeMap;

const JWT_KEY_ID: &str = "0-0Fp51UZykfaiCJrfTE3+oMI8zvDteYfPtR+2n1R+z8w=";
const JWT_SIGNING_KEY: &str = "b5f500d55cb44715107249ccd8a5c0136cfb2788dbb71b90a4f142423bacaf38";
const API: &str = "https://media-services-public.vrt.be/vualto-video-aggregator-web/rest/external";

#[derive(Debug, PartialEq)]
enum Kind {
    /// VRT NWS / Sporza article, with the player's client name.
    News(&'static str),
    VrtMax,
    DagelijkseKost,
    Radio1,
}

fn kind(url: &str) -> Option<Kind> {
    let h = host(url);
    let p = path_parts(url);
    let ps: Vec<&str> = p.iter().map(String::as_str).collect();
    let date = |y: &str, m: &str, d: &str| y.len() == 4 && m.len() == 2 && d.len() == 2 && [y, m, d].iter().all(|s| s.chars().all(|c| c.is_ascii_digit()));
    let lang = |l: &str| l.len() == 2 && l.chars().all(|c| c.is_ascii_lowercase());
    match (h.as_str(), ps.as_slice()) {
        ("vrt.be", ["vrtnws", l, y, m, d, _slug, ..]) if lang(l) && date(y, m, d) => Some(Kind::News("vrtnieuws")),
        ("sporza.be", [l, y, m, d, _slug, ..]) if lang(l) && date(y, m, d) => Some(Kind::News("sporza")),
        ("vrt.be", ["vrtnu" | "vrtmax", "a-z", _, _, _, ..]) => Some(Kind::VrtMax),
        ("dagelijksekost.een.be" | "dagelijksekost.vrt.be", ["gerechten", _, ..]) => Some(Kind::DagelijkseKost),
        ("radio1.be", ["lees", _, ..]) | ("radio1.be", ["luister", "select", _, ..]) => Some(Kind::Radio1),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

/// The signed player info the token endpoint wants.
fn player_info(exp: f64) -> String {
    let payload = json!({
        "exp": (exp * 1000.0).round() / 1000.0,
        "platform": "desktop",
        "app": {"type": "browser", "name": "Chrome"},
        "device": "undefined (undefined)",
        "os": {"name": "Windows", "version": "10"},
        "player": {"name": "VRT web player", "version": "5.1.1-prod-2025-02-14T08:44:16\""},
    });
    jwt_hs256(&payload, JWT_SIGNING_KEY.as_bytes(), &[("kid", JWT_KEY_ID)])
}

/// The aggregator's answer for `video_id` (a `pbs-pub-...$vid-...` stream id or a `md-ast-...` asset id).
async fn call_api(http: &Http, video_id: &str, client: &str, id_token: Option<&str>, version: &str) -> Result<Value> {
    let t = http
        .post_json(&format!("{API}/{version}/tokens"), &json!({"identityToken": id_token.unwrap_or(""), "playerInfo": player_info(now() + 900.0)}), &[])
        .await?;
    let token = jstr(&t, &["vrtPlayerToken"]).ok_or_else(|| ExtractError::parse("VRT: no player token"))?;
    let u = format!(
        "{API}/{version}/videos/{}?vrtPlayerToken={}&client={}",
        crate::extract::util::enc(video_id),
        crate::extract::util::enc(&token),
        crate::extract::util::enc(client)
    );
    let (status, v) = http.get_json_status(&u, &[]).await?;
    if status == 404 && jstr(&v, &["code"]).is_none() {
        return Err(ExtractError::new("NOT_FOUND", "VRT: video not found"));
    }
    Ok(v)
}

fn formats_from(data: &Value) -> (Vec<Format>, BTreeMap<String, Vec<Subtitle>>) {
    let mut formats = Vec::new();
    for t in data["targetUrls"].as_array().into_iter().flatten() {
        let (Some(u), Some(ty)) = (jstr(t, &["url"]), jstr(t, &["type"])) else { continue };
        let ty = ty.to_ascii_uppercase();
        match ty.as_str() {
            "HLS" | "HLS_AES" => formats.push(Format::hls(&ty, &u)),
            "MPEG_DASH" => {
                let mut f = Format::dash(&ty, &u);
                f.preference = Some(-1);
                formats.push(f);
            }
            "HDS" | "HSS" => {}
            _ => {
                let ext = url_ext(&u).unwrap_or_else(|| "mp4".into());
                formats.push(Format::http(&ty, &u, &ext));
            }
        }
    }
    let mut subs: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for s in data["subtitleUrls"].as_array().into_iter().flatten() {
        if s["type"].as_str() != Some("CLOSED") {
            continue;
        }
        if let Some(u) = jstr(s, &["url"]) {
            let ext = url_ext(&u).unwrap_or_else(|| "vtt".into());
            subs.entry("nl".into()).or_default().push(Subtitle { url: u, ext, name: None });
        }
    }
    (formats, subs)
}

/// The aggregator's answer as a video, or the error its `code` means.
fn media_from(data: &Value, id: &str, extractor: &str, url: &str) -> Result<Media> {
    let (formats, subtitles) = formats_from(data);
    if formats.is_empty() {
        if data["drm"].as_str().is_some_and(|d| !d.is_empty()) || data["drm"].is_object() {
            return Err(ExtractError::drm("VRT"));
        }
        let code = jstr(data, &["code"]).unwrap_or_default();
        return Err(match code.as_str() {
            "CONTENT_AVAILABLE_ONLY_FOR_BE_RESIDENTS" | "CONTENT_AVAILABLE_ONLY_IN_BE" | "CONTENT_UNAVAILABLE_VIA_PROXY" => {
                ExtractError::new("GEO_BLOCKED", "VRT: this video plays only in Belgium (try --proxy)")
            }
            "CONTENT_AVAILABLE_ONLY_FOR_BE_RESIDENTS_AND_EXPATS" | "CONTENT_IS_AGE_RESTRICTED" | "CONTENT_REQUIRES_AUTHENTICATION" => {
                ExtractError::login("VRT MAX: this video needs a VRT account (use --cookies from a signed-in browser)")
            }
            "" => ExtractError::unavailable("VRT: no streams for this video"),
            c => ExtractError::unavailable(format!("VRT: {c}")),
        });
    }
    let live = jstr(data, &["mediaType"]).is_some_and(|t| t.eq_ignore_ascii_case("live"));
    Ok(Media {
        id: id.to_string(),
        title: jstr(data, &["title"]).unwrap_or_else(|| id.to_string()),
        extractor: extractor.into(),
        webpage_url: url.to_string(),
        description: jstr(data, &["shortDescription"]),
        duration: jnum(data, &["duration"]).map(|ms| ms / 1000.0),
        thumbnail: jstr(data, &["posterImageUrl"]),
        is_live: Some(live),
        formats,
        subtitles,
        ..Default::default()
    })
}

/// The video references of a VRT NWS / Sporza page (the legacy `vrtvideo` element, or the `mediaReference`s of
/// the page data), with the player client the element names.
fn news_refs(html: &str) -> (Vec<String>, Option<String>) {
    let mut refs: Vec<String> = Vec::new();
    let mut client = None;
    if let Some(m) = Regex::new(r#"<[^>]+class="[^"]*\bvrtvideo\b[^"]*"[^>]*>"#).unwrap().find(html) {
        let tag = m.as_str();
        let attr = |n: &str| search(tag, &[&format!(r#"\b{n}="([^"]+)""#)]).map(|v| html_unescape(&v));
        if let Some(asset) = attr("data-video-id").or_else(|| attr("data-videoid")) {
            let full = match attr("data-publication-id").or_else(|| attr("data-publicationid")) {
                Some(p) => format!("{p}${asset}"),
                None => asset,
            };
            refs.push(full);
        }
        client = attr("data-client-code").or_else(|| attr("data-client"));
    }
    // Sporza: the JSON-LD names the player embed (`player.vrt.be/sporza/embed.html?video=<ref>`).
    for c in Regex::new(r#""mediaReference"\s*:\s*"([^"]+)"|player\.vrt\.be/[a-z]+/embed\.html\?video=([^&"\\]+)"#).unwrap().captures_iter(html) {
        let raw = c.get(1).or_else(|| c.get(2)).map(|m| m.as_str()).unwrap_or_default();
        let r = raw.replace("\\u0024", "$").replace("%24", "$");
        if !r.is_empty() && !refs.contains(&r) {
            refs.push(r);
        }
    }
    (refs, client)
}

async fn extract_news(http: &Http, url: &str, default_client: &str) -> Result<Extracted> {
    let (page, item) = split_item(url);
    let (_, html) = http.get_text(&page, &[]).await?;
    let (refs, client) = news_refs(&html);
    let client = client.unwrap_or_else(|| default_client.to_string());
    let pick = item.or_else(|| (refs.len() == 1).then(|| refs[0].clone()));
    if let Some(r) = pick {
        let data = call_api(http, &r, &client, None, "v2").await?;
        let mut m = media_from(&data, &r, "VRT", &page)?;
        let desc = meta(&html, &["og:description", "twitter:description", "description"]).filter(|d| d != "…");
        m.description = m.description.or(desc);
        if m.title == r {
            m.title = meta(&html, &["og:title"]).unwrap_or(m.title);
        }
        return Ok(Extracted::Video(m));
    }
    if refs.is_empty() {
        return Err(ExtractError::unavailable("VRT: no video in this article"));
    }
    Ok(Extracted::Playlist(Playlist {
        id: path_parts(&page).pop().unwrap_or_default(),
        title: meta(&html, &["og:title"]).unwrap_or_default(),
        extractor: "VRT".into(),
        webpage_url: page.clone(),
        entries: refs.iter().map(|r| Entry { url: item_link(&page, r), id: Some(r.clone()), ..Default::default() }).collect(),
        ..Default::default()
    }))
}

/// The value of cookie `name` that dx would send to `url` (from `--cookies`), never logged.
fn cookie(http: &Http, url: &str, name: &str) -> Option<String> {
    let h = http.cookie_header(url)?;
    h.split(';').map(str::trim).find_map(|kv| kv.strip_prefix(name)?.strip_prefix('=').map(str::to_string)).filter(|v| !v.is_empty())
}

const VIDEO_PAGE_QUERY: &str = "query VideoPage($pageId: ID!) { page(id: $pageId) { ... on EpisodePage { title ldjson player { modes { streamId } } } } }";

async fn extract_vrtmax(http: &Http, url: &str) -> Result<Extracted> {
    let page_id = url::Url::parse(url).map(|u| u.path().to_string()).unwrap_or_default();
    let access = cookie(http, "https://www.vrt.be/vrtmax/sso", "vrtnu-site_profile_at");
    let video_token = cookie(http, "https://www.vrt.be/vrtmax/sso", "vrtnu-site_profile_vt");
    let api = format!("https://www.vrt.be/vrtnu-api/graphql{}/v1", if access.is_some() { "" } else { "/public" });
    let bearer = access.as_ref().map(|a| format!("Bearer {a}"));
    let mut headers = vec![("x-vrt-client-name", "WEB"), ("x-vrt-client-version", "1.5.9"), ("x-vrt-zone", "default")];
    if let Some(b) = bearer.as_deref() {
        headers.push(("Authorization", b));
    }
    let meta_v = http.post_json(&api, &json!({"operationName": "VideoPage", "query": VIDEO_PAGE_QUERY, "variables": {"pageId": page_id}}), &headers).await?;
    let pg = &meta_v["data"]["page"];
    let stream_id = jstr(pg, &["player", "modes", "0", "streamId"]).ok_or_else(|| ExtractError::unavailable("VRT MAX: no video on this page"))?;
    let data = call_api(http, &stream_id, "vrtnu-web@PROD", video_token.as_deref(), "v2").await.map_err(|e| {
        if e.code == "NOT_FOUND" && video_token.is_none() {
            ExtractError::login("VRT MAX: this video needs a VRT account (use --cookies from a signed-in browser)")
        } else {
            e
        }
    })?;
    let mut m = media_from(&data, &stream_id, "vrtmax", url)?;
    if let Some(t) = jstr(pg, &["title"]) {
        m.title = t;
    }
    // The page's JSON-LD gives the description and air date.
    for ld in pg["ldjson"].as_array().into_iter().flatten().filter_map(|s| s.as_str()).filter_map(|s| serde_json::from_str::<Value>(s).ok()) {
        m.description = m.description.or_else(|| jstr(&ld, &["description"]));
        if m.timestamp.is_none() {
            m.timestamp = jstr(&ld, &["publication", "0", "startDate"]).and_then(|d| unix_from_iso(&d));
        }
    }
    m.upload_date = m.timestamp.map(date_from_unix);
    Ok(Extracted::Video(m))
}

async fn extract_dagelijksekost(http: &Http, url: &str) -> Result<Extracted> {
    let (final_url, html) = http.get_text(url, &[]).await?;
    let id = search(&html, &[r#"\\?"vrt_videoId\\?"\s*:\s*\\?"([^"\\]+)\\?""#, r#"vrt\.be/vrtmax/embed/([^"'?#\s]+)"#, r#"data-url=["']((?:md-ast|pbs-pub)-[^"']+)["']"#])
        .ok_or_else(|| ExtractError::unavailable("Dagelijkse Kost: no video in this recipe"))?;
    let data = call_api(http, &id, "dako@prod", None, "v1").await?;
    let mut m = media_from(&data, &id, "DagelijkseKost", &final_url)?;
    let title = search(&html, &[r#"(?s)class="[^"]*dish-metadata__title[^"]*"[^>]*>\s*([^<]+?)\s*<"#]).map(|t| html_unescape(&t)).or_else(|| meta(&html, &["twitter:title", "og:title"]));
    if let Some(t) = title {
        m.title = t.split(" | ").next().unwrap_or(&t).trim().to_string();
    }
    m.description = meta(&html, &["description", "twitter:description", "og:description"]).or(m.description);
    Ok(Extracted::Video(m))
}

async fn extract_radio1(http: &Http, url: &str) -> Result<Extracted> {
    let (page, item) = split_item(url);
    let (final_url, html) = http.get_text(&page, &[]).await?;
    let nd = next_data(&html);
    let it = nd.as_ref().map(|n| &n["props"]["pageProps"]["item"]).filter(|v| v.is_object());
    let Some(it) = it else {
        if final_url.contains("/vrtmax/") {
            return Err(ExtractError::unavailable("Radio 1: this page moved to VRT MAX, whose radio pages dx doesn't read yet"));
        }
        return Err(ExtractError::unavailable("Radio 1: no audio or video on this page"));
    };
    let mut refs: Vec<(String, Option<String>)> = Vec::new();
    let mut push = |v: &Value| {
        if let Some(r) = jstr(v, &["mediaReference"]) {
            if !refs.iter().any(|(x, _)| *x == r) {
                refs.push((r, jstr(v, &["title"])));
            }
        }
    };
    push(it);
    for p in it["paragraphs"].as_array().into_iter().flatten() {
        push(p);
    }
    let pick = item.or_else(|| (refs.len() == 1).then(|| refs[0].0.clone()));
    if let Some(r) = pick {
        let data = call_api(http, &r, "null", None, "v2").await?;
        let mut m = media_from(&data, &r, "Radio1Be", &page)?;
        if let Some(t) = refs.iter().find(|(x, _)| *x == r).and_then(|(_, t)| t.clone()) {
            m.title = t;
        }
        return Ok(Extracted::Video(m));
    }
    if refs.is_empty() {
        return Err(ExtractError::unavailable("Radio 1: no audio or video on this page"));
    }
    Ok(Extracted::Playlist(Playlist {
        id: jstr(it, &["id"]).unwrap_or_default(),
        title: jstr(it, &["title"]).or_else(|| meta(&html, &["og:title"])).unwrap_or_default(),
        extractor: "Radio1Be".into(),
        webpage_url: page.clone(),
        entries: refs.into_iter().map(|(r, t)| Entry { url: item_link(&page, &r), id: Some(r), title: t, ..Default::default() }).collect(),
        ..Default::default()
    }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::News(client) => extract_news(http, url, client).await,
        Kind::VrtMax => extract_vrtmax(http, url).await,
        Kind::DagelijkseKost => extract_dagelijksekost(http, url).await,
        Kind::Radio1 => extract_radio1(http, url).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_tokens_and_targets() {
        assert_eq!(kind("https://www.vrt.be/vrtnws/nl/2019/05/15/beelden-van-binnenkant-notre-dame-een-maand-na-de-brand/"), Some(Kind::News("vrtnieuws")));
        assert_eq!(kind("https://sporza.be/nl/2019/05/15/de-belgian-cats-zijn-klaar-voor-het-ek/"), Some(Kind::News("sporza")));
        assert_eq!(kind("https://www.vrt.be/vrtmax/a-z/meisjes/6/meisjes-s6a5/"), Some(Kind::VrtMax));
        assert_eq!(kind("https://www.vrt.be/vrtnu/a-z/taboe/3/taboe-s3a4/"), Some(Kind::VrtMax));
        assert_eq!(kind("https://dagelijksekost.een.be/gerechten/hachis-parmentier-met-witloof"), Some(Kind::DagelijkseKost));
        assert_eq!(kind("https://radio1.be/luister/select/de-ochtend/komt-n-va-volgend-jaar-op-in-wallonie"), Some(Kind::Radio1));
        assert_eq!(kind("https://radio1.be/lees/europese-unie-wil-onmiddellijke-humanitaire-pauze?view=web"), Some(Kind::Radio1));
        assert!(kind("https://www.vrt.be/vrtnws/nl/").is_none());
        assert!(kind("https://www.vrt.be/vrtmax/a-z/meisjes/").is_none());
        let jwt = player_info(1_700_000_000.123);
        let parts: Vec<&str> = jwt.split('.').collect();
        assert_eq!(parts.len(), 3);
        let payload = String::from_utf8(crate::extract::util::base64_decode(parts[1]).unwrap()).unwrap();
        assert!(payload.contains("\"exp\":1700000000.123") && payload.contains("VRT web player"));
        let html = r#"{"mediaReference":"pbs-pub-7855$vid-2ca5","x":1} <div class="vrtvideo" data-video-id="vid-1" data-publication-id="pbs-pub-1" data-client-code="vrtnieuws">"#;
        let (refs, client) = news_refs(html);
        assert_eq!(refs, vec!["pbs-pub-1$vid-1".to_string(), "pbs-pub-7855$vid-2ca5".into()]);
        assert_eq!(client.as_deref(), Some("vrtnieuws"));
        let (refs, _) = news_refs(r#""embedUrl":"https://player.vrt.be/sporza/embed.html?video=pbs-pub-f2c8$vid-1f11&skin=default""#);
        assert_eq!(refs, vec!["pbs-pub-f2c8$vid-1f11".to_string()]);
        let d = serde_json::json!({"title": "T", "duration": 31200, "targetUrls": [{"type": "hls", "url": "https://x/.m3u8?f=1"}, {"type": "mpeg_dash", "url": "https://x/.mpd"}],
            "subtitleUrls": [{"type": "CLOSED", "url": "https://x/s.vtt"}]});
        let m = media_from(&d, "id", "VRT", "https://x").unwrap();
        assert_eq!((m.title.as_str(), m.duration, m.formats.len()), ("T", Some(31.2), 2));
        assert_eq!(m.subtitles["nl"][0].ext, "vtt");
        let e = media_from(&serde_json::json!({"code": "CONTENT_AVAILABLE_ONLY_FOR_BE_RESIDENTS_AND_EXPATS"}), "id", "VRT", "https://x").unwrap_err();
        assert_eq!(e.code, "LOGIN_REQUIRED");
    }
}
