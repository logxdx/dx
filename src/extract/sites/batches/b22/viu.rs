//! Viu, as yt-dlp's Viu extractors:
//! - Viu: `<cc>.viu.com/<lang>/media/<id>`: the clip API gives the HLS link and subtitle files.
//! - ViuPlaylist: `www.viu.com/<lang>/listing/playlist-<id>`: the container API lists the clips.
//! - ViuOTT: `viu.com/ott/<cc>/<lang>/vod/<id>`: the product detail (geo-fenced: no product outside the country), a
//!   guest bearer token from the API gateway, then the playback API's MP4 renditions. A series page is a playlist
//!   of its episodes (`...#dx-item=<id>` opens one alone). Premium episodes answer LOGIN_REQUIRED (yt-dlp's trick that
//!   rewrites the 3-minute preview's duration is a paywall bypass and is not ported).
//! - ViuOTTIndonesia: `viu.com/ott/<cc>/<lang>/all/video-...-<id>`: a guest identity token, then the content API's
//!   HLS link; the page's `__INITIAL_STATE__` has the details and subtitles.
//!
//! All of Viu is geo-fenced to its markets (Asia, the Middle East); from elsewhere it answers 403 (GEO_BLOCKED).

use super::common::{rand_str, rx, search, split_item, uuid4};
use crate::extract::util::{json_after_re, json_ld, jstr};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle};
use serde_json::{json, Value};
use std::collections::BTreeMap;

#[derive(Debug, PartialEq)]
enum Kind {
    Clip(String),
    Playlist(String),
    Ott { cc: String, lang: String, id: String },
    Indonesia(String),
}

fn kind(url: &str) -> Option<Kind> {
    let (base, _) = split_item(url);
    if let Some(c) = rx(r"^https?://[^/]+\.viu\.com/[a-z]{2}/media/(\d+)").captures(base) {
        return Some(Kind::Clip(c[1].to_string()));
    }
    if let Some(c) = rx(r"^https?://www\.viu\.com/[^/]+/listing/playlist-(\d+)").captures(base) {
        return Some(Kind::Playlist(c[1].to_string()));
    }
    if let Some(c) = rx(r"^https?://(?:www\.)?viu\.com/ott/([a-z]{2})/([a-z]{2}-[a-z]{2})/vod/(\d+)").captures(base) {
        return Some(Kind::Ott { cc: c[1].to_string(), lang: c[2].to_string(), id: c[3].to_string() });
    }
    rx(r"^https?://www\.viu\.com/ott/\w+/\w+/all/video-[\w-]+-(\d+)").captures(base).map(|c| Kind::Indonesia(c[1].to_string()))
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn geo() -> ExtractError {
    ExtractError::new("GEO_BLOCKED", "Viu: this title is not available in your country")
}

/// A Viu answer refused at the CDN (CloudFront's 403 page) is the geo fence.
fn geo_or(e: ExtractError) -> ExtractError {
    if e.code == "HTTP_FORBIDDEN" {
        geo()
    } else {
        e
    }
}

async fn web_api(http: &Http, path: &str) -> Result<Value> {
    let v = http.get_json(&format!("https://www.viu.com/api/{path}"), &[]).await.map_err(geo_or)?;
    let r = v.get("response").cloned().unwrap_or(Value::Null);
    if jstr(&r, &["status"]).as_deref() != Some("success") {
        return Err(ExtractError::unavailable(format!("Viu said: {}", jstr(&r, &["message"]).unwrap_or_else(|| "no response".into()))));
    }
    Ok(r)
}

/// `subtitle_<lang>_<ext>` keys of a clip object.
fn clip_subtitles(v: &Value) -> BTreeMap<String, Vec<Subtitle>> {
    let mut subs: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for (k, u) in v.as_object().into_iter().flatten() {
        let (Some(c), Some(u)) = (rx(r"^subtitle_([^_]+)_(vtt|srt)$").captures(k), u.as_str()) else { continue };
        subs.entry(c[1].to_string()).or_default().push(Subtitle { url: u.to_string(), ext: c[2].to_string(), name: None });
    }
    subs
}

async fn clip(http: &Http, id: &str, url: &str) -> Result<Extracted> {
    let r = web_api(http, &format!("clip/load?appid=viu_desktop&fmt=json&id={id}")).await?;
    let v = r.pointer("/item/0").cloned().ok_or_else(|| ExtractError::unavailable("Viu: no such clip"))?;
    let path = jstr(&v, &["urlpathd"]).or_else(|| jstr(&v, &["urlpath"]));
    let m3u8 = match (path, jstr(&v, &["tdirforwhole"]), jstr(&v, &["jwhlsfile"])) {
        (Some(p), Some(t), Some(h)) => format!("{p}/{t}/{h}"),
        _ => jstr(&v, &["href"]).ok_or_else(|| ExtractError::unavailable("Viu: the clip has no stream"))?,
    };
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title: jstr(&v, &["title"]).unwrap_or_else(|| id.to_string()),
        extractor: "viu".into(),
        webpage_url: url.to_string(),
        description: jstr(&v, &["description"]),
        playlist: jstr(&v, &["moviealbumshowname"]),
        duration: jstr(&v, &["duration"]).and_then(|d| d.parse().ok()),
        subtitles: clip_subtitles(&v),
        formats: vec![Format::hls("hls", &m3u8)],
        ..Default::default()
    }))
}

async fn playlist(http: &Http, id: &str, url: &str) -> Result<Extracted> {
    let r = web_api(http, &format!("container/load?appid=viu_desktop&fmt=json&id=playlist-{id}")).await?;
    let c = r.get("container").cloned().unwrap_or(Value::Null);
    let entries = c
        .get("item")
        .and_then(|a| a.as_array())
        .into_iter()
        .flatten()
        .filter_map(|i| {
            let iid = jstr(i, &["id"]).or_else(|| i.get("id").and_then(|n| n.as_u64()).map(|n| n.to_string()))?;
            Some(Entry { url: format!("https://www.viu.com/en/media/{iid}"), title: jstr(i, &["title"]), id: Some(iid), ..Default::default() })
        })
        .collect();
    Ok(Extracted::Playlist(Playlist {
        id: id.to_string(),
        title: jstr(&c, &["title"]).unwrap_or_else(|| id.to_string()),
        extractor: "viu:playlist".into(),
        webpage_url: url.to_string(),
        entries,
        ..Default::default()
    }))
}

fn area_id(cc: &str) -> Option<u32> {
    match cc.to_ascii_uppercase().as_str() {
        "HK" => Some(1),
        "SG" => Some(2),
        "TH" => Some(4),
        "PH" => Some(5),
        _ => None,
    }
}

fn language_flag(lang: &str) -> u32 {
    match lang.to_ascii_lowercase().as_str() {
        "zh-hk" => 1,
        "zh-cn" => 2,
        _ => 3,
    }
}

/// `s1080p` -> 1080.
fn height_of(name: &str) -> Option<u32> {
    search(name, &[r"s(\d+)p"]).and_then(|h| h.parse().ok())
}

async fn ott(http: &Http, cc: &str, lang: &str, id: &str, url: &str) -> Result<Extracted> {
    let (_, single) = split_item(url);
    let mut q = format!("https://www.viu.com/ott/{cc}/index.php?r=vod/ajax-detail&platform_flag_label=web&product_id={id}");
    if let Some(a) = area_id(cc) {
        q.push_str(&format!("&area_id={a}"));
    }
    let detail = http.get_json(&q, &[]).await.map_err(geo_or)?;
    let data = detail.get("data").cloned().unwrap_or(Value::Null);
    let video = data.get("current_product").filter(|p| p.is_object()).cloned().ok_or_else(geo)?;
    let series = data.get("series").cloned().unwrap_or(Value::Null);
    if single.is_none() && jstr(&video, &["series_id"]).is_some() {
        let mut eps: Vec<&Value> = series.get("product").and_then(|p| p.as_array()).map(|p| p.iter().collect()).unwrap_or_default();
        if !eps.is_empty() {
            eps.sort_by_key(|e| jstr(e, &["number"]).and_then(|n| n.parse::<i64>().ok()).unwrap_or(0));
            let entries = eps
                .iter()
                .filter_map(|e| {
                    let pid = jstr(e, &["product_id"])?;
                    Some(Entry {
                        url: format!("https://www.viu.com/ott/{cc}/{lang}/vod/{pid}/#dx-item={pid}"),
                        title: jstr(e, &["synopsis"]).map(|s| s.trim().to_string()),
                        id: Some(pid),
                        ..Default::default()
                    })
                })
                .collect();
            return Ok(Extracted::Playlist(Playlist {
                id: jstr(&video, &["series_id"]).unwrap_or_else(|| id.to_string()),
                title: jstr(&series, &["name"]).unwrap_or_else(|| id.to_string()),
                extractor: "viu:ott".into(),
                webpage_url: url.to_string(),
                entries,
                ..Default::default()
            }));
        }
    }
    let ccs = jstr(&video, &["ccs_product_id"]).ok_or_else(|| ExtractError::parse("Viu: the product has no stream id"))?;
    let token_url = format!("https://api-gateway-global.viu.com/api/auth/token?v={}000", rand_str("0123456789", 10));
    let body = json!({"countryCode": cc.to_ascii_uppercase(), "platform": "browser", "platformFlagLabel": "web", "language": "en", "uuid": uuid4(), "carrierId": "0"});
    let tok = http.post_json(&token_url, &body, &[]).await.map_err(geo_or)?;
    let token = jstr(&tok, &["token"]).ok_or_else(|| ExtractError::parse("Viu: no guest token"))?;
    let auth = format!("Bearer {token}");
    let play_url = format!(
        "https://api-gateway-global.viu.com/api/playback/distribute?ccs_product_id={ccs}&language_flag_id={}",
        language_flag(lang)
    );
    let (_, play) = http.get_json_status(&play_url, &[("Authorization", &auth), ("Referer", url), ("Origin", url)]).await.map_err(geo_or)?;
    let code = play.pointer("/status/code").and_then(|c| c.as_i64()).unwrap_or(0);
    let stream = play.pointer("/data/stream").filter(|s| s.is_object()).cloned();
    let Some(stream) = stream.filter(|_| code <= 0) else {
        return Err(ExtractError::login(format!(
            "Viu: this title is for VIP members{}; dx does not log in to Viu",
            jstr(&play, &["status", "message"]).map(|m| format!(" ({m})")).unwrap_or_default()
        )));
    };
    let mut formats = Vec::new();
    for (name, u) in stream.get("url").and_then(|u| u.as_object()).into_iter().flatten() {
        let Some(u) = u.as_str().filter(|u| u.starts_with("http")) else { continue };
        let mut f = Format::http(name, u, "mp4");
        f.height = height_of(name);
        f.filesize = stream.pointer(&format!("/size/{name}")).and_then(|s| s.as_u64());
        formats.push(f);
    }
    if formats.is_empty() {
        return Err(ExtractError::drm("Viu"));
    }
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for s in video.get("subtitle").and_then(|a| a.as_array()).into_iter().flatten() {
        let lang = jstr(s, &["name"]).unwrap_or_else(|| "und".into());
        if let Some(u) = jstr(s, &["url"]) {
            subtitles.entry(lang.clone()).or_default().push(Subtitle { url: u, ext: "srt".into(), name: Some(format!("Spoken text for {lang}")) });
        }
        if let Some(u) = jstr(s, &["second_subtitle_url"]) {
            subtitles.entry(format!("{lang}_ost")).or_default().push(Subtitle { url: u, ext: "srt".into(), name: Some(format!("On-screen text for {lang}")) });
        }
    }
    let title = jstr(&video, &["synopsis"]).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title: title.unwrap_or_else(|| id.to_string()),
        extractor: "viu:ott".into(),
        webpage_url: url.to_string(),
        description: jstr(&video, &["description"]),
        playlist: jstr(&series, &["name"]),
        duration: stream.get("duration").and_then(|d| d.as_f64().or_else(|| d.as_str()?.parse().ok())),
        thumbnail: jstr(&video, &["cover_image_url"]),
        subtitles,
        formats,
        ..Default::default()
    }))
}

async fn indonesia(http: &Http, id: &str, url: &str) -> Result<Extracted> {
    let (_, page) = http.get_text(url, &[]).await.map_err(geo_or)?;
    let device = uuid4();
    let session = uuid4();
    let base_q = format!("ver=1.0&fmt=json&aver=5.0&appver=2.0&appid=viu_desktop&platform=desktop&iid={device}");
    let hdrs = [("x-session-id", session.as_str()), ("x-client", "browser")];
    let ident = http.post_json(&format!("https://um.viuapi.io/user/identity?{base_q}"), &json!({"deviceId": device}), &hdrs).await.map_err(geo_or)?;
    let token = jstr(&ident, &["token"]).ok_or_else(|| ExtractError::parse("Viu: no identity token"))?;
    let content = http
        .post_empty(
            &format!("https://um.viuapi.io/drm/v1/content/{id}"),
            &[("Authorization", token.as_str()), ("x-session-id", session.as_str()), ("x-client", "browser"), ("ccode", "ID")],
        )
        .await
        .map_err(geo_or)?;
    let m3u8 = jstr(&content, &["playUrl"]).filter(|u| u.starts_with("http"));
    let state = json_after_re(&page, &rx(r"window\.__INITIAL_STATE__\s*=")).unwrap_or(Value::Null);
    let clip = state.pointer("/content/clipDetails").cloned().unwrap_or(Value::Null);
    let Some(m3u8) = m3u8 else {
        if clip.get("drm").is_some_and(|d| !d.is_null() && d != &json!(false)) {
            return Err(ExtractError::drm("Viu"));
        }
        return Err(ExtractError::login("Viu: no stream for this title without a Viu Premium account"));
    };
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for (k, v) in clip.as_object().into_iter().flatten() {
        let (Some(c), Some(u)) = (rx(r"^subtitle_([\w-]+)_(\w+)$").captures(k), v.as_str()) else { continue };
        let list = subtitles.entry(c[1].to_string()).or_default();
        list.push(Subtitle { url: u.to_string(), ext: c[2].to_string(), name: None });
        if &c[2] == "vtt" {
            list.push(Subtitle { url: format!("{}srt", u.strip_suffix("vtt").unwrap_or(u)), ext: "srt".into(), name: None });
        }
    }
    let episode = json_ld(&page).into_iter().find(|v| matches!(jstr(v, &["@type"]).as_deref(), Some("TVEpisode" | "Movie"))).unwrap_or(Value::Null);
    let ts = jstr(&episode, &["dateCreated"]).and_then(|s| crate::extract::util::unix_from_iso(&s));
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title: jstr(&clip, &["title"]).or_else(|| jstr(&clip, &["display_title"])).or_else(|| jstr(&episode, &["name"])).unwrap_or_else(|| id.to_string()),
        extractor: "viu:ott:indonesia".into(),
        webpage_url: url.to_string(),
        description: jstr(&clip, &["description"]).or_else(|| jstr(&episode, &["description"])),
        duration: clip.get("duration").and_then(|d| d.as_f64().or_else(|| d.as_str()?.parse().ok())),
        thumbnail: jstr(&episode, &["image", "url"]),
        timestamp: ts,
        upload_date: ts.map(crate::extract::util::date_from_unix),
        age_limit: match jstr(&clip, &["internal_age_rating"]).as_deref() {
            Some("ADULTS") => Some(18),
            Some("teens") => Some(13),
            _ => None,
        },
        subtitles,
        formats: vec![Format::hls("hls", &m3u8)],
        ..Default::default()
    }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Clip(id) => clip(http, &id, url).await,
        Kind::Playlist(id) => playlist(http, &id, url).await,
        Kind::Ott { cc, lang, id } => ott(http, &cc, &lang, &id, url).await,
        Kind::Indonesia(id) => indonesia(http, &id, url).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(kind("https://www.viu.com/en/media/1116705532?containerId=playlist-22168059"), Some(Kind::Clip("1116705532".into())));
        assert_eq!(kind("https://india.viu.com/en/media/1126286865"), Some(Kind::Clip("1126286865".into())));
        assert_eq!(kind("https://www.viu.com/en/listing/playlist-22461380"), Some(Kind::Playlist("22461380".into())));
        assert_eq!(
            kind("http://www.viu.com/ott/sg/en-us/vod/3421/The%20Prime%20Minister%20and%20I"),
            Some(Kind::Ott { cc: "sg".into(), lang: "en-us".into(), id: "3421".into() })
        );
        assert!(matches!(kind("https://www.viu.com/ott/hk/zh-hk/vod/430078/x#dx-item=430078"), Some(Kind::Ott { .. })));
        assert_eq!(
            kind("https://www.viu.com/ott/id/id/all/video-japanese-drama-tv_shows-detective_conan_episode_793-1165863142?containerId=playlist-26271226"),
            Some(Kind::Indonesia("1165863142".into()))
        );
        assert!(!matches("https://www.viu.com/"));
    }

    #[test]
    fn parts() {
        assert_eq!(height_of("s1080p"), Some(1080));
        assert_eq!(area_id("sg"), Some(2));
        assert_eq!(language_flag("zh-cn"), 2);
        let subs = clip_subtitles(&json!({"subtitle_en_vtt": "https://x/en.vtt", "subtitle_zh_srt": "https://x/zh.srt", "title": "t"}));
        assert_eq!(subs.keys().cloned().collect::<Vec<_>>(), vec!["en", "zh"]);
    }
}
