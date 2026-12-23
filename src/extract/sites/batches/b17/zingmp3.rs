//! Zing MP3 (`zingmp3.vn`, the old `mp3.zing.vn`): songs, music videos, podcast episodes and embeds
//! (`/bai-hat|video-clip|eps|embed/<slug>/<id>.html`), albums and playlists, the chart pages (`/zing-chart`,
//! `/moi-phat-hanh`, `/top100`, `/podcast-discover`, `/zing-chart-tuan/...`, `/the-loai-video/...`), artists'
//! song/album/single/video lists (`/<artist>/bai-hat|album|single|video|song`), hubs, live radio and podcasts
//! (`/pgr|cgr/<slug>/<id>.html`, `/cgr`, `/top-podcast`, `/podcast-new`). Every API call is signed the way the web
//! player does it in the open (SHA-256 of the sorted parameters, HMAC-SHA512 with the player's key). Zing MP3 plays
//! only in Vietnam: elsewhere the site redirects to its restriction page and the API refuses (GEO_BLOCKED).

use crate::extract::util::{abs_url, enc, url_join};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle};
use serde_json::Value;
use std::collections::BTreeMap;

const DOMAIN: &str = "https://zingmp3.vn";
const API_KEY: &str = "X5BM3w8N7MKozC0B85o4KMlzLZKhV00y";
const SECRET: &[u8] = b"acOrvUS15XRW2o9JksiK1KgQ6Vbds8ZW";
const PER_PAGE: u32 = 50;

fn slug(kind: &str) -> &'static str {
    match kind {
        "bai-hat" | "embed" => "/api/v2/page/get/song",
        "video-clip" => "/api/v2/page/get/video",
        "song-streaming" => "/api/v2/song/get/streaming",
        "liveradio" => "/api/v2/livestream/get/info",
        "eps" => "/api/v2/page/get/podcast-episode",
        "episode-streaming" => "/api/v2/podcast/episode/get/streaming",
        "playlist" | "album" => "/api/v2/page/get/playlist",
        "pgr" => "/api/v2/page/get/podcast-program",
        "pgr-list" => "/api/v2/podcast/episode/get/list",
        "cgr" => "/api/v2/page/get/podcast-category",
        "cgr-list" => "/api/v2/podcast/program/get/list-by-cate",
        "cgrs" => "/api/v2/page/get/podcast-categories",
        "zing-chart" => "/api/v2/page/get/chart-home",
        "zing-chart-tuan" => "/api/v2/page/get/week-chart",
        "moi-phat-hanh" => "/api/v2/page/get/newrelease-chart",
        "the-loai-video" => "/api/v2/video/get/list",
        "info-artist" => "/api/v2/page/get/artist",
        "user-list-song" => "/api/v2/song/get/list",
        "user-list-video" => "/api/v2/video/get/list",
        "hub" => "/api/v2/page/get/hub-detail",
        "new-release" => "/api/v2/chart/get/new-release",
        "top100" => "/api/v2/page/get/top-100",
        "podcast-new" => "/api/v2/podcast/program/get/list-by-type",
        "top-podcast" => "/api/v2/podcast/program/get/top-episode",
        // `podcast-discover` and anything else: the chart home, as yt-dlp's table falls through to it.
        _ => "/api/v2/page/get/chart-home",
    }
}

fn hmac_sha512_hex(key: &[u8], msg: &[u8]) -> String {
    use sha2::{Digest, Sha512};
    let mut k = [0u8; 128];
    if key.len() > 128 {
        k[..64].copy_from_slice(&Sha512::digest(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha512::new();
    inner.update(k.map(|b| b ^ 0x36));
    inner.update(msg);
    let mut outer = Sha512::new();
    outer.update(k.map(|b| b ^ 0x5c));
    outer.update(inner.finalize());
    super::common::hex(&outer.finalize())
}

/// The signed API link for `kind` with `params` (yt-dlp's `_api_url`).
fn api_url(kind: &str, params: &[(&str, String)]) -> String {
    use sha2::{Digest, Sha256};
    let s = slug(kind);
    let mut p: Vec<(String, String)> = params.iter().map(|(k, v)| (k.to_string(), v.clone())).collect();
    p.push(("ctime".into(), "1".into()));
    let mut sorted = p.clone();
    sorted.sort();
    let joined: String = sorted.iter().map(|(k, v)| format!("{k}={v}")).collect();
    let sha = super::common::hex(&Sha256::digest(joined.as_bytes()));
    let sig = hmac_sha512_hex(SECRET, format!("{s}{sha}").as_bytes());
    let q: Vec<String> = p.iter().map(|(k, v)| format!("{}={}", enc(k), enc(v))).chain([format!("apiKey={API_KEY}"), format!("sig={sig}")]).collect();
    format!("{DOMAIN}{s}?{}", q.join("&"))
}

struct Api<'a> {
    http: &'a Http,
    cookie: String,
}

impl<'a> Api<'a> {
    /// A session: the first (empty) song call sets the cookies the API wants, unless `--cookies` gave some.
    async fn new(http: &'a Http) -> Result<Api<'a>> {
        let mut cookie = String::new();
        if !http.has_cookies_for(DOMAIN) {
            if let Ok((_, _, c)) = http.get_with_cookies(&api_url("bai-hat", &[("id", String::new())]), &[]).await {
                cookie = c.join("; ");
            }
        }
        Ok(Api { http, cookie })
    }

    async fn call(&self, kind: &str, params: &[(&str, String)]) -> Result<Value> {
        let u = api_url(kind, params);
        let h: Vec<(&str, &str)> = if self.cookie.is_empty() { vec![] } else { vec![("Cookie", self.cookie.as_str())] };
        let r = self.http.get_json(&u, &h).await?;
        if r["err"].as_i64().is_some_and(|e| e != 0) {
            let msg = r["msg"].as_str().unwrap_or("error").to_string();
            if r["err"].as_i64() == Some(-403) || msg.contains("not available in your country") {
                if restricted(self.http).await {
                    return Err(ExtractError::new("GEO_BLOCKED", "Zing MP3 plays only in Vietnam"));
                }
            }
            return Err(ExtractError::unavailable(format!("Zing MP3: {msg}")));
        }
        Ok(r["data"].clone())
    }
}

/// Whether the site sends this client to its restriction page (outside Vietnam).
async fn restricted(http: &Http) -> bool {
    match http.client().get(DOMAIN).header("User-Agent", &http.user_agent).send().await {
        Ok(r) => r.url().path().contains("restrict"),
        Err(_) => false,
    }
}

#[derive(Debug, PartialEq)]
enum Kind {
    /// (`bai-hat|video-clip|embed|eps`, id).
    Song(String, String),
    /// (`album|playlist`, id).
    Album(String, String),
    ChartHome(String),
    WeekChart(String),
    /// (region, id).
    ChartVideo(String, String),
    /// (artist alias, list type).
    User(String, String),
    Hub(String),
    LiveRadio(String),
    /// (`pgr|cgr`, id).
    PodcastEpisodes(String, String),
    Podcast(String),
}

fn kind(url: &str) -> Option<Kind> {
    let b = r"^https?://(?:mp3\.zing|zingmp3)\.vn/";
    let tmpl = |types: &str| format!(r"{b}({types})/[^/?#]+/(\w+)(?:\.html|\?)");
    let cap = |p: &str| crate::extract::util::regex_cached(p).ok().and_then(|r| r.captures(url)).map(|c| (1..c.len()).map(|i| c.get(i).map(|m| m.as_str().to_string()).unwrap_or_default()).collect::<Vec<_>>());
    if let Some(c) = cap(&tmpl("bai-hat|video-clip|embed|eps")) {
        return Some(Kind::Song(c[0].clone(), c[1].clone()));
    }
    if let Some(c) = cap(&tmpl("album|playlist")) {
        return Some(Kind::Album(c[0].clone(), c[1].clone()));
    }
    if let Some(c) = cap(&format!(r"{b}(zing-chart|moi-phat-hanh|top100|podcast-discover)/?(?:[#?]|$)")) {
        return Some(Kind::ChartHome(c[0].clone()));
    }
    if let Some(c) = cap(&tmpl("zing-chart-tuan")) {
        return Some(Kind::WeekChart(c[1].clone()));
    }
    if let Some(c) = cap(&format!(r"{b}the-loai-video/([^/]+)/([^\.]+)")) {
        return Some(Kind::ChartVideo(c[0].clone(), c[1].clone()));
    }
    if let Some(c) = cap(&format!(r"{b}hub/[^/?#]+/([^./?#]+)")) {
        return Some(Kind::Hub(c[0].clone()));
    }
    if let Some(c) = cap(&format!(r"{b}liveradio/(\w+)(?:\.html|\?)")) {
        return Some(Kind::LiveRadio(c[0].clone()));
    }
    if let Some(c) = cap(&tmpl("pgr|cgr")) {
        return Some(Kind::PodcastEpisodes(c[0].clone(), c[1].clone()));
    }
    if let Some(c) = cap(&format!(r"{b}(cgr|top-podcast|podcast-new)/?(?:[#?]|$)")) {
        return Some(Kind::Podcast(c[0].clone()));
    }
    if let Some(c) = cap(&format!(r"{b}([^/]+)/(bai-hat|single|album|video|song)/?(?:[?#]|$)")) {
        return Some(Kind::User(c[0].clone(), c[1].clone()));
    }
    None
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// Entries for the `link` of each item.
fn items(v: &Value) -> Vec<Entry> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| {
            let link = i["link"].as_str()?;
            Some(Entry {
                url: url_join(DOMAIN, link),
                id: i["encodeId"].as_str().map(str::to_string),
                title: i["title"].as_str().map(str::to_string),
                duration: i["duration"].as_f64(),
                uploader: i["artistsNames"].as_str().map(str::to_string),
            })
        })
        .collect()
}

fn playlist(id: &str, title: Option<&str>, url: &str, extractor: &str, entries: Vec<Entry>) -> Extracted {
    Extracted::Playlist(Playlist { id: id.into(), title: title.unwrap_or(id).into(), extractor: extractor.into(), webpage_url: url.into(), entries, ..Default::default() })
}

/// All pages of a paged list (`hasMore`, `total`).
async fn paged(api: &Api<'_>, kind: &str, params: &[(&str, String)]) -> Result<Vec<Entry>> {
    let mut out = Vec::new();
    for page in 1..=100u32 {
        let mut p = params.to_vec();
        p.push(("page", page.to_string()));
        p.push(("count", PER_PAGE.to_string()));
        let d = api.call(kind, &p).await?;
        out.extend(items(&d["items"]));
        let total = d["total"].as_u64();
        if d["hasMore"].as_bool() != Some(true) || total.is_some_and(|t| out.len() as u64 > t) {
            break;
        }
    }
    Ok(out)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let k = kind(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let api = Api::new(http).await?;
    let id = |s: &str| vec![("id", s.to_string())];
    match k {
        Kind::Song(ty, sid) => song(&api, url, &ty, &sid).await,
        Kind::Album(ty, aid) => {
            let d = api.call(&ty, &id(&aid)).await?;
            let pid = d["encodeId"].as_str().unwrap_or(&aid).to_string();
            Ok(playlist(&pid, d["title"].as_str(), url, "zingmp3:album", items(&d["song"]["items"])))
        }
        Kind::ChartHome(ty) => {
            let mut p = id(&ty);
            if ty == "podcast-discover" {
                p.push(("type", "discover".into()));
            }
            let d = api.call(&ty, &p).await?;
            let list: Vec<Entry> = match ty.as_str() {
                "top100" => d.as_array().into_iter().flatten().flat_map(|s| items(&s["items"])).collect(),
                "zing-chart" => items(&d["RTChart"]["items"]),
                _ => items(&d["items"]),
            };
            Ok(playlist(&ty, None, url, "zingmp3:chart-home", list))
        }
        Kind::WeekChart(wid) => {
            let d = api.call("zing-chart-tuan", &id(&wid)).await?;
            let title = format!("zing-chart-{}", d["country"].as_str().unwrap_or(""));
            Ok(playlist(&wid, Some(&title), url, "zingmp3:week-chart", items(&d["items"])))
        }
        Kind::ChartVideo(region, vid) => {
            let list = paged(&api, "the-loai-video", &[("id", vid.clone()), ("type", "genre".into())]).await?;
            Ok(playlist(&vid, Some(&format!("the-loai-video_{region}")), url, "zingmp3:chart-music-video", list))
        }
        Kind::User(alias, ty) => {
            if alias == "new-release" && (ty == "song" || ty == "album") {
                let d = api.call("new-release", &[("type", ty.clone())]).await?;
                return Ok(playlist(&format!("{alias}-{ty}"), None, url, "zingmp3:user", items(&d)));
            }
            let info = api.call("info-artist", &[("alias", alias.clone())]).await?;
            let uid = info["id"].as_str().map(str::to_string).unwrap_or_else(|| alias.clone());
            let list = match ty.as_str() {
                "bai-hat" | "video" | "song" => {
                    let kind = if ty == "video" { "user-list-video" } else { "user-list-song" };
                    paged(&api, kind, &[("id", uid.clone()), ("type", "artist".into())]).await?
                }
                _ => {
                    let section = if ty == "album" { "aAlbum" } else { "aSingle" };
                    info["sections"].as_array().into_iter().flatten().filter(|s| s["sectionId"] == section).flat_map(|s| items(&s["items"])).collect()
                }
            };
            let title = [info["name"].as_str().unwrap_or(""), ty.as_str()].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join(" - ");
            Ok(playlist(&uid, Some(&title), url, "zingmp3:user", list))
        }
        Kind::Hub(hid) => {
            let d = api.call("hub", &id(&hid)).await?;
            let list = d["sections"].as_array().into_iter().flatten().filter(|s| s["sectionId"] == "hub").flat_map(|s| items(&s["items"])).collect();
            Ok(playlist(&hid, d["title"].as_str(), url, "zingmp3:hub", list))
        }
        Kind::LiveRadio(rid) => {
            let d = api.call("liveradio", &id(&rid)).await?;
            let m3u8 = d["streaming"].as_str().filter(|s| !s.is_empty()).ok_or_else(|| ExtractError::unavailable("Zing MP3: this radio is offline"))?;
            Ok(Extracted::Video(Media {
                id: rid.clone(),
                title: d["title"].as_str().unwrap_or(&rid).to_string(),
                extractor: "zingmp3:liveradio".into(),
                webpage_url: url.to_string(),
                description: d["description"].as_str().map(str::to_string),
                thumbnail: ["thumbnail", "thumbnailM", "thumbnailV", "thumbnailH"].iter().find_map(|k| d[*k].as_str().filter(|u| u.starts_with("http")).map(str::to_string)),
                view_count: d["activeUsers"].as_u64(),
                like_count: d["totalReaction"].as_u64(),
                is_live: Some(true),
                formats: vec![Format::hls("hls", m3u8)],
                ..Default::default()
            }))
        }
        Kind::PodcastEpisodes(ty, pid) => {
            let info = api.call(&ty, &id(&pid)).await?;
            let list = paged(&api, if ty == "pgr" { "pgr-list" } else { "cgr-list" }, &id(&pid)).await?;
            Ok(playlist(&pid, info["title"].as_str(), url, "zingmp3:podcast-episode", list))
        }
        Kind::Podcast(ty) => {
            let mut p = id(&ty);
            if ty == "podcast-new" {
                p.push(("type", "new".into()));
            }
            let d = api.call(if ty == "cgr" { "cgrs" } else { &ty }, &p).await?;
            Ok(playlist(&ty, None, url, "zingmp3:podcast", items(&d["items"])))
        }
    }
}

/// Formats from a streaming answer: `{"128": url, "320": "VIP", "hls": {...}, "mp4": {...}}`.
fn formats_of(source: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    for (k, v) in source.as_object().into_iter().flatten() {
        if v.is_null() || v == "VIP" || v == "" {
            continue;
        }
        if k != "mp4" && k != "hls" {
            let Some(u) = v.as_str() else { continue };
            let mut f = Format::http(k, &abs_url(u), "mp3").audio_only("mp3");
            f.abr = k.parse().ok();
            f.tbr = f.abr;
            out.push(f);
            continue;
        }
        for (res, u) in v.as_object().into_iter().flatten() {
            let Some(u) = u.as_str().filter(|u| !u.is_empty()) else { continue };
            if k == "hls" {
                out.push(Format::hls(&format!("hls-{res}"), &abs_url(u)));
            } else {
                out.push(Format { height: res.trim_end_matches('p').parse().ok(), ..Format::http(&format!("mp4-{res}"), &abs_url(u), "mp4") });
            }
        }
    }
    out
}

async fn song(api: &Api<'_>, url: &str, ty: &str, sid: &str) -> Result<Extracted> {
    let item = api.call(ty, &[("id", sid.to_string())]).await?;
    let item_id = item["encodeId"].as_str().unwrap_or(sid).to_string();
    let source = match ty {
        "video-clip" => {
            let mut s = item["streaming"].clone();
            let old = format!("http://api.mp3.zing.vn/api/mobile/video/getvideoinfo?requestdata={}", enc(&format!("{{\"id\":\"{item_id}\"}}")));
            if let Ok(v) = api.http.get_json(&old, &[]).await {
                if let Some(o) = s.as_object_mut() {
                    o.insert("mp4".into(), v["source"].clone());
                }
            }
            s
        }
        "eps" => api.call("episode-streaming", &[("id", item_id.clone())]).await.unwrap_or_default(),
        _ => api.call("song-streaming", &[("id", item_id.clone())]).await.unwrap_or_default(),
    };
    let formats = formats_of(&source);
    if formats.is_empty() {
        if item["msg"].as_str() == Some("Sorry, this content is not available in your country.") {
            return Err(ExtractError::new("GEO_BLOCKED", "Zing MP3 plays this only in Vietnam"));
        }
        return Err(ExtractError::login("Zing MP3: this song is only for VIP accounts"));
    }
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    if let Some(l) = item["lyric"].as_str().filter(|l| l.starts_with("http")) {
        subtitles.insert("origin".into(), vec![Subtitle { url: l.into(), ext: crate::extract::util::url_ext(l).unwrap_or_else(|| "lrc".into()), name: None }]);
    }
    let s = |k: &str| item[k].as_str().filter(|x| !x.is_empty()).map(str::to_string);
    Ok(Extracted::Video(Media {
        id: item_id.clone(),
        title: s("title").or_else(|| s("alias")).unwrap_or(item_id),
        extractor: "zingmp3".into(),
        webpage_url: url.to_string(),
        thumbnail: s("thumbnailM").or_else(|| s("thumbnail")),
        duration: item["duration"].as_f64(),
        uploader: s("artistsNames").or_else(|| s("artists_names")).or_else(|| item["artists"][0]["name"].as_str().map(str::to_string)),
        tags: item["album"]["title"].as_str().or(item["album"]["name"].as_str()).map(str::to_string).into_iter().collect(),
        subtitles,
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds() {
        let s = |t: &str, i: &str| Some(Kind::Song(t.into(), i.into()));
        assert_eq!(kind("https://mp3.zing.vn/bai-hat/Xa-Mai-Xa-Bao-Thy/ZWZB9WAB.html"), s("bai-hat", "ZWZB9WAB"));
        assert_eq!(kind("https://zingmp3.vn/video-clip/Suong-Hoa-Dua-Loi-K-ICM-RYO/ZO8ZF7C7.html"), s("video-clip", "ZO8ZF7C7"));
        assert_eq!(kind("https://zingmp3.vn/eps/Cham-x-Ban-Noi-Goi-La-Nha/ZZD9ACWI.html"), s("eps", "ZZD9ACWI"));
        assert_eq!(kind("https://zingmp3.vn/embed/song/ZWZEI76B?start=false"), s("embed", "ZWZEI76B"));
        assert_eq!(kind("https://zingmp3.vn/album/Ca-Phe-Quan-Quen-Hoang-Dung-My-Anh-Da-LAB-Thinh-Suy/ZOC7WUZC.html"), Some(Kind::Album("album".into(), "ZOC7WUZC".into())));
        assert_eq!(kind("http://mp3.zing.vn/playlist/Duong-Hong-Loan-apollobee/IWCAACCB.html"), Some(Kind::Album("playlist".into(), "IWCAACCB".into())));
        assert_eq!(kind("https://zingmp3.vn/zing-chart"), Some(Kind::ChartHome("zing-chart".into())));
        assert_eq!(kind("https://zingmp3.vn/podcast-discover"), Some(Kind::ChartHome("podcast-discover".into())));
        assert_eq!(kind("https://zingmp3.vn/zing-chart-tuan/Bai-hat-Viet-Nam/IWZ9Z08I.html"), Some(Kind::WeekChart("IWZ9Z08I".into())));
        assert_eq!(kind("https://zingmp3.vn/the-loai-video/Viet-Nam/IWZ9Z08I.html"), Some(Kind::ChartVideo("Viet-Nam".into(), "IWZ9Z08I".into())));
        assert_eq!(kind("https://zingmp3.vn/Mr-Siro/bai-hat"), Some(Kind::User("Mr-Siro".into(), "bai-hat".into())));
        assert_eq!(kind("https://zingmp3.vn/new-release/album"), Some(Kind::User("new-release".into(), "album".into())));
        assert_eq!(kind("https://zingmp3.vn/hub/Nhac-Moi/IWZ9Z0CA.html"), Some(Kind::Hub("IWZ9Z0CA".into())));
        assert_eq!(kind("https://zingmp3.vn/liveradio/IWZ979UB.html"), Some(Kind::LiveRadio("IWZ979UB".into())));
        assert_eq!(kind("https://zingmp3.vn/pgr/Nhac-Moi-Moi-Ngay/68Z9W66B.html"), Some(Kind::PodcastEpisodes("pgr".into(), "68Z9W66B".into())));
        assert_eq!(kind("https://zingmp3.vn/cgr/Am-nhac/IWZ980AO.html"), Some(Kind::PodcastEpisodes("cgr".into(), "IWZ980AO".into())));
        assert_eq!(kind("https://zingmp3.vn/cgr"), Some(Kind::Podcast("cgr".into())));
        assert_eq!(kind("https://zingmp3.vn/top-podcast"), Some(Kind::Podcast("top-podcast".into())));
        assert_eq!(kind("https://zingmp3.vn/"), None);
    }

    #[test]
    fn signing() {
        // yt-dlp's `_api_url('bai-hat', {'id': 'ZWZB9WAB'})`.
        let u = api_url("bai-hat", &[("id", "ZWZB9WAB".into())]);
        assert!(u.starts_with("https://zingmp3.vn/api/v2/page/get/song?id=ZWZB9WAB&ctime=1&apiKey=X5BM3w8N7MKozC0B85o4KMlzLZKhV00y&sig="));
        assert!(u.ends_with("fdfad3ba810e7d8c655b0f25d97f9ca21bd937fb855d9f086e64a710ff057f1419cfa8a0bf94ff91664998212385d34abb645896257066242282bb4c069e6c8c"));
    }

    #[test]
    fn stream_formats() {
        let v: Value = serde_json::from_str(r#"{"128":"//a/x.mp3","320":"VIP","hls":{"720p":"https://h/x.m3u8"},"mp4":{"480p":"https://m/x.mp4"}}"#).unwrap();
        let f = formats_of(&v);
        assert_eq!(f.len(), 3);
        let a = f.iter().find(|f| f.format_id == "128").unwrap();
        assert_eq!((a.url.as_str(), a.abr, a.acodec.as_deref()), ("https://a/x.mp3", Some(128.0), Some("mp3")));
        assert_eq!(f.iter().find(|f| f.format_id == "mp4-480p").unwrap().height, Some(480));
    }
}
