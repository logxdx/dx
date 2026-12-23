//! Dangal Play (yt-dlp's DangalPlay, DangalPlaySeason):
//! - an episode (`dangalplay.com/shows/<series>/<episode>`): its metadata from the OTT catalog API, then the playback
//!   details (`v2/users/get_all_details`), a request the web app signs with an MD5 of the ids, the user id, the time
//!   and the key its own script ships. Playback needs a signed-in user: pass the `otv_user_id` of the browser's local
//!   storage as `--add-header "X-Dangalplay-User: <otv_user_id>"` (optionally `<otv_user_id>@<REGION>`, the two-letter
//!   `region` of the local storage; `IN` by default), else LOGIN_REQUIRED;
//! - a show or one of its episode ranges (`dangalplay.com/shows/<series>[/<range>/episodes]`): its episodes.

use super::common::{json, now_unix, post_status, re};
use crate::extract::util::{enc, jnum, jstr};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;
use std::sync::OnceLock;

const SITE: &str = "Dangal Play";
const API: &str = "https://ottapi.dangalplay.com";
// Public keys of the web app (https://www.dangalplay.com/main.*.js), sent by every browser.
const AUTH_TOKEN: &str = "jqeGWxRKK7FK5zEk3xCM";
const SIGN_KEY: &str = "f53d31a4377e4ef31fa0";
const USER_HEADER: &str = "x-dangalplay-user";

enum Page {
    Episode(String, String),
    Season(String, Option<String>),
}

fn page(url: &str) -> Option<Page> {
    static EP: OnceLock<regex::Regex> = OnceLock::new();
    static SEASON: OnceLock<regex::Regex> = OnceLock::new();
    if let Some(c) = re(&SEASON, r"^https?://(?:www\.)?dangalplay\.com/shows/([^/?#]+)(?:/(ep-[^/?#]+)/episodes)?/?(?:$|[?#])").captures(url) {
        return Some(Page::Season(c[1].to_string(), c.get(2).map(|m| m.as_str().to_string())));
    }
    let c = re(&EP, r"^https?://(?:www\.)?dangalplay\.com/shows/([^/?#]+)/([^/?#]+)/?(?:$|[?#])").captures(url)?;
    if &c[2] == "episodes" {
        return None;
    }
    Some(Page::Episode(c[1].to_string(), c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    page(url).is_some()
}

/// (otv user id, region) from `--add-header "X-Dangalplay-User: <id>[@REGION]"`.
fn user(http: &Http) -> Option<(String, String)> {
    let v = http.extra_headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(USER_HEADER))?.1.trim().to_string();
    let (id, region) = v.split_once('@').map(|(a, b)| (a.to_string(), b.to_ascii_uppercase())).unwrap_or((v, "IN".into()));
    (id.len() == 32 && id.chars().all(|c| c.is_ascii_hexdigit())).then_some((id.to_ascii_lowercase(), region))
}

async fn call(http: &Http, path: &str, region: &str, query: &str) -> Result<Value> {
    json(http, &format!("{API}/{path}?auth_token={AUTH_TOKEN}&region={region}{query}"), SITE, &[("Accept", "application/json")]).await
}

/// The signed body of a playback-details request.
fn playback_body(meta: &Value, user_id: &str, region: &str, ts: i64) -> Option<String> {
    use md5::{Digest, Md5};
    let catalog = jstr(meta, &["catalog_id"])?;
    let content = jstr(meta, &["content_id"])?;
    let ts = ts.to_string();
    let sig: String = Md5::digest(format!("{catalog}{content}{user_id}{ts}{SIGN_KEY}").as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
    Some(
        serde_json::json!({
            "catalog_id": catalog, "content_id": content, "category": "", "region": region,
            "auth_token": AUTH_TOKEN, "id": user_id, "md5": sig, "ts": ts,
        })
        .to_string(),
    )
}

async fn episode(http: &Http, url: &str, series: &str, slug: &str) -> Result<Extracted> {
    let region = user(http).map(|u| u.1).unwrap_or_else(|| "IN".into());
    let meta = call(http, &format!("catalogs/shows/{}/episodes/{}.gzip", enc(series), enc(slug)), &region, "&item_language=").await?;
    let meta = meta["data"].clone();
    let Some((uid, region)) = user(http) else {
        return Err(ExtractError::login(
            "Dangal Play: playback needs a signed-in user; pass the otv_user_id of your browser's local storage as \
             --add-header \"X-Dangalplay-User: <otv_user_id>\" (append @<REGION> if your region is not IN)",
        ));
    };
    let body = playback_body(&meta, &uid, &region, now_unix()).ok_or_else(|| ExtractError::parse(format!("{SITE}: the episode has no ids")))?;
    let (status, text) = post_status(http, &format!("{API}/v2/users/get_all_details.gzip"), body, "application/json", &[("Accept", "application/json")]).await?;
    let v: Value = serde_json::from_str(&text).unwrap_or_default();
    if status == 422 {
        let code = jstr(&v, &["error", "code"]).unwrap_or_default();
        let msg = jstr(&v, &["error", "message"]).unwrap_or_default();
        return Err(match code.as_str() {
            "1016" => ExtractError::login("Dangal Play: the user id has expired or is invalid"),
            "4028" => ExtractError::login("Dangal Play: the login region is unspecified or wrong (append @<REGION> to the user id)"),
            _ => ExtractError::new("EXTRACTOR_FAILED", format!("{SITE}: {code}: {msg}")),
        });
    }
    if !(200..300).contains(&status) {
        return Err(super::common::status_error(SITE, "the playback API", status));
    }
    let d = &v["data"];
    let m3u8 = jstr(d, &["adaptive_url"])
        .filter(|u| u.starts_with("http"))
        .or_else(|| d["adaptive_urls"]["hd"]["hls"].as_array().into_iter().flatten().find_map(|x| jstr(x, &["playback_url"]).filter(|u| u.starts_with("http"))))
        .ok_or_else(|| ExtractError::unavailable(format!("{SITE}: no stream for this episode")))?;
    let mut formats = vec![Format::hls("hls", &m3u8)];
    formats[0].ext = "mp4".into();
    Ok(Extracted::Video(Media {
        id: jstr(&meta, &["content_id"]).unwrap_or_else(|| slug.to_string()),
        title: jstr(&meta, &["display_title"]).or_else(|| jstr(&meta, &["title"])).unwrap_or_else(|| slug.to_string()),
        extractor: "dangalplay".into(),
        webpage_url: url.to_string(),
        duration: jnum(&meta, &["duration"]),
        timestamp: jnum(&meta, &["release_date_uts"]).map(|n| n as i64),
        upload_date: jnum(&meta, &["release_date_uts"]).map(|n| crate::extract::util::date_from_unix(n as i64)),
        description: jstr(&meta, &["description"]),
        channel: jstr(&meta, &["show_name"]),
        formats,
        ..Default::default()
    }))
}

async fn season(http: &Http, url: &str, series: &str, sub: Option<String>) -> Result<Extracted> {
    let region = user(http).map(|u| u.1).unwrap_or_else(|| "IN".into());
    let subs: Vec<String> = match &sub {
        Some(s) => vec![s.clone()],
        None => {
            let info = call(http, &format!("catalogs/shows/items/{}.gzip", enc(series)), &region, "&item_language=").await?;
            info["data"]["subcategories"].as_array().into_iter().flatten().filter_map(|s| jstr(s, &["friendly_id"])).collect()
        }
    };
    let mut entries = Vec::new();
    for s in &subs {
        let Ok(data) = call(http, &format!("catalogs/shows/items/{}/subcategories/{}/episodes.gzip", enc(series), enc(s)), &region, "&order_by=asc&status=published").await else {
            continue;
        };
        for ep in data["data"]["items"].as_array().into_iter().flatten() {
            let Some(slug) = jstr(ep, &["friendly_id"]) else { continue };
            entries.push(Entry {
                url: format!("https://www.dangalplay.com/shows/{series}/{slug}"),
                id: jstr(ep, &["content_id"]).or(Some(slug.clone())),
                title: jstr(ep, &["display_title"]).or_else(|| jstr(ep, &["title"])),
                duration: jnum(ep, &["duration"]),
                uploader: None,
            });
        }
    }
    if entries.is_empty() {
        return Err(ExtractError::unavailable(format!("{SITE}: no episodes found")));
    }
    let id = match &sub {
        Some(s) => format!("{series}-{s}"),
        None => series.to_string(),
    };
    Ok(Extracted::Playlist(Playlist { title: id.clone(), id, extractor: "dangalplay:season".into(), webpage_url: url.to_string(), uploader: None, entries }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match page(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Page::Episode(series, slug) => episode(http, url, &series, &slug).await,
        Page::Season(series, sub) => season(http, url, &series, sub).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert!(matches!(
            page("https://www.dangalplay.com/shows/kitani-mohabbat-hai-season-2/kitani-mohabbat-hai-season-2-ep-number-01"),
            Some(Page::Episode(s, e)) if s == "kitani-mohabbat-hai-season-2" && e == "kitani-mohabbat-hai-season-2-ep-number-01"
        ));
        assert!(matches!(page("https://www.dangalplay.com/shows/kitani-mohabbat-hai-season-1"), Some(Page::Season(s, None)) if s == "kitani-mohabbat-hai-season-1"));
        assert!(matches!(
            page("https://www.dangalplay.com/shows/kitani-mohabbat-hai-season-1/ep-01-30-1/episodes"),
            Some(Page::Season(_, Some(r))) if r == "ep-01-30-1"
        ));
        assert!(page("https://www.dangalplay.com/shows/x/episodes").is_none());
        assert!(page("https://www.dangalplay.com/movies/x").is_none());
    }

    #[test]
    fn signature() {
        let meta = serde_json::json!({"catalog_id":"c","content_id":"k"});
        let body: Value = serde_json::from_str(&playback_body(&meta, "u", "IN", 1700000000).unwrap()).unwrap();
        use md5::{Digest, Md5};
        let want: String = Md5::digest(b"cku1700000000f53d31a4377e4ef31fa0").iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(body["md5"], want.as_str());
        assert_eq!(body["ts"], "1700000000");
        assert_eq!(body["region"], "IN");
    }
}
