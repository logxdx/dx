//! Brightcove Video Cloud players (`players.brightcove.net/<account>/<player>_<embed>/index.html?videoId=<id>` or
//! `?playlistId=<id>`), through the Playback API with the policy key the player itself uses (read from the player's
//! `config.json`, or its JavaScript). Pages with an in-page `<video-js data-video-id>` player or a Brightcove iframe
//! are sent here by the generic extractor. DRM-protected sources are left out.

use crate::extract::util::{base64_decode, enc, host, jnum, jstr, path_parts, query_param, unix_from_iso, unsmuggle_referer};
use crate::extract::{ExtractError, Extracted, Entry, Format, Http, Media, Playlist, Result, Subtitle, Thumbnail};
use regex::Regex;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, OnceLock};

struct Ref {
    account: String,
    player: String,
    embed: String,
    kind: &'static str,
    id: String,
}

pub fn matches(url: &str) -> bool {
    parse_ref(url).is_some() || legacy_query(url).is_some()
}

/// The query of an old Brightcove (Flash era) player link: `c.brightcove.com/services/viewer/htmlFederated?...`,
/// `link.brightcove.com/services/player/bcpid<n>?bctid=...`, or `brightcove:<query>`, with the video id names
/// (`videoId`, `videoID`, `idVideo`, `bctid`) spelled `@videoPlayer` and `bckey` spelled `playerKey`, as yt-dlp does.
fn legacy_query(url: &str) -> Option<Vec<(String, String)>> {
    let url = unsmuggle_referer(url).0;
    let query = if let Some(q) = url.strip_prefix("brightcove:") {
        q.to_string()
    } else {
        let h = host(&url);
        if !(h == "brightcove.com" || h.ends_with(".brightcove.com")) {
            return None;
        }
        let u = url::Url::parse(&url).ok()?;
        if !(u.path().starts_with("/services") || u.path().starts_with("/viewer")) {
            return None;
        }
        u.query()?.to_string()
    };
    let pairs = url::form_urlencoded::parse(query.as_bytes())
        .map(|(k, v)| {
            let k = match k.as_ref() {
                "videoId" | "videoID" | "idVideo" | "bctid" => "@videoPlayer".to_string(),
                "bckey" => "playerKey".to_string(),
                k => k.to_string(),
            };
            (k, v.into_owned())
        })
        .collect();
    Some(pairs)
}

/// The publisher (account) id a legacy `playerKey` carries: its second comma-separated part, base64 of a big-endian
/// 64-bit number (`~` standing for `=`).
fn publisher_from_key(key: &str) -> Option<u64> {
    let part = key.split(',').nth(1)?.replace('~', "=");
    let b = base64_decode(&part)?;
    Some(u64::from_be_bytes(b.try_into().ok()?))
}

/// An old player link as the new player's link (`players.brightcove.net/<publisher>/default_default`), as yt-dlp does.
async fn legacy(http: &Http, url: &str) -> Result<Extracted> {
    let (url, smuggled) = unsmuggle_referer(url);
    let q = legacy_query(&url).ok_or_else(|| ExtractError::unsupported(&url))?;
    let get = |k: &str| q.iter().find(|(n, _)| n == k).map(|(_, v)| v.trim().to_string()).filter(|v| !v.is_empty());
    let Some(video) = get("@videoPlayer") else {
        return Err(ExtractError::unsupported(&url));
    };
    let referer = get("linkBaseURL").or(smuggled).unwrap_or_else(|| url.clone());
    static BCPID: OnceLock<Regex> = OnceLock::new();
    let player_id = get("playerID").or_else(|| BCPID.get_or_init(|| Regex::new(r"/bcpid(\d+)").unwrap()).captures(&url).map(|c| c[1].to_string()));
    let mut publisher = get("publisherId").or_else(|| get("publisherID")).filter(|p| p.chars().all(|c| c.is_ascii_digit()));
    if publisher.is_none() {
        let mut key = get("playerKey").filter(|k| k.contains(','));
        if key.is_none() {
            if let Some(pid) = player_id.filter(|p| p.chars().all(|c| c.is_ascii_digit())) {
                if let Ok((_, page)) = http.get_text(&format!("https://link.brightcove.com/services/player/bcpid{pid}"), &[("Referer", &referer)]).await {
                    static KEY: OnceLock<Regex> = OnceLock::new();
                    key = KEY.get_or_init(|| Regex::new(r#"<param\s+name="playerKey"\s+value="([\w~,-]+)""#).unwrap()).captures(&page).map(|c| c[1].to_string());
                }
            }
        }
        publisher = key.as_deref().and_then(publisher_from_key).map(|p| p.to_string());
    }
    let publisher = publisher.ok_or_else(|| ExtractError::unavailable("Brightcove: this old player link names no account, and its player page is gone"))?;
    let new = format!("https://players.brightcove.net/{publisher}/default_default/index.html?videoId={}", enc(&video));
    Ok(Extracted::Url { url: crate::extract::util::smuggle_referer(&new, &referer) })
}

fn parse_ref(url: &str) -> Option<Ref> {
    if host(url) != "players.brightcove.net" {
        return None;
    }
    let p = path_parts(url);
    let account = p.first().filter(|a| a.chars().all(|c| c.is_ascii_digit()))?.clone();
    let (player, embed) = p.get(1)?.split_once('_')?;
    let (kind, id) = match (query_param(url, "videoId"), query_param(url, "playlistId")) {
        (Some(v), _) => ("video", v),
        (None, Some(pl)) => ("playlist", pl),
        _ => return None,
    };
    Some(Ref { account, player: player.into(), embed: embed.into(), kind, id })
}

fn key_cache() -> &'static Mutex<HashMap<String, String>> {
    static C: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    C.get_or_init(Default::default)
}

async fn policy_key(http: &Http, r: &Ref) -> Result<String> {
    let base = format!("https://players.brightcove.net/{}/{}_{}/", r.account, r.player, r.embed);
    if let Ok(cfg) = http.get_json(&format!("{base}config.json"), &[]).await {
        if let Some(pk) = jstr(&cfg, &["video_cloud", "policy_key"]) {
            return Ok(pk);
        }
    }
    let (_, js) = http.get_text(&format!("{base}index.min.js"), &[]).await?;
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"policyKey\s*:\s*["']([^"']+)["']"#).unwrap());
    re.captures(&js)
        .map(|c| c[1].to_string())
        .ok_or_else(|| ExtractError::parse("Brightcove: no policy key in the player"))
}

/// One Playback API video object as a video.
fn media_from(v: &Value, r: &Ref, headers: &BTreeMap<String, String>) -> Result<Media> {
    let id = jstr(v, &["id"]).unwrap_or_else(|| r.id.clone());
    let mut formats = Vec::new();
    let mut drm = false;
    let sources: Vec<&Value> = v["sources"].as_array().map(|a| a.iter().collect()).unwrap_or_default();
    let any_https = sources.iter().any(|s| jstr(s, &["src"]).is_some_and(|u| u.starts_with("https:")));
    for s in sources {
        let Some(src) = jstr(s, &["src"]) else { continue };
        if any_https && src.starts_with("http:") {
            continue; // The same stream over plain HTTP.
        }
        if s.get("key_systems").is_some_and(|k| k.as_object().is_some_and(|o| !o.is_empty())) || jstr(s, &["container"]).as_deref() == Some("WVM") {
            drm = true;
            continue;
        }
        let t = jstr(s, &["type"]).unwrap_or_default().to_ascii_lowercase();
        let container = jstr(s, &["container"]).unwrap_or_default();
        let mut f = if t.contains("mpegurl") || container == "M2TS" {
            Format::hls(&format!("hls-{}", formats.len()), &src)
        } else if t.contains("dash") {
            Format::dash(&format!("dash-{}", formats.len()), &src)
        } else if t.contains("ism") {
            continue;
        } else {
            let tbr = jnum(s, &["avg_bitrate"]).map(|b| b / 1000.0);
            let h = jnum(s, &["height"]).map(|x| x as u32);
            let w = jnum(s, &["width"]).map(|x| x as u32);
            let ext = if container.is_empty() { "mp4".to_string() } else { container.to_ascii_lowercase() };
            let fid = ["http".to_string(), tbr.map(|t| format!("{}k", t as u64)).unwrap_or_default(), h.map(|h| format!("{h}p")).unwrap_or_default()]
                .into_iter()
                .filter(|x| !x.is_empty())
                .collect::<Vec<_>>()
                .join("-");
            let mut f = Format::http(&fid, &src, &ext);
            f.tbr = tbr;
            f.filesize = jnum(s, &["size"]).map(|x| x as u64);
            if w == Some(0) && h == Some(0) {
                f = f.audio_only("mp4a.40.2");
            } else {
                f.width = w;
                f.height = h;
                f.vcodec = jstr(s, &["codec"]);
            }
            f
        };
        f.http_headers = headers.clone();
        formats.push(f);
    }
    if formats.is_empty() {
        if drm {
            return Err(ExtractError::drm("Brightcove"));
        }
        let msg = v["errors"].as_array().and_then(|e| e.first()).and_then(|e| jstr(e, &["message"]).or_else(|| jstr(e, &["error_subcode"])));
        return Err(ExtractError::unavailable(format!("Brightcove: {}", msg.unwrap_or_else(|| "no playable source".into()))));
    }
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for t in v["text_tracks"].as_array().into_iter().flatten() {
        if jstr(t, &["kind"]).as_deref() != Some("captions") {
            continue;
        }
        let Some(src) = jstr(t, &["src"]).filter(|s| s.starts_with("http")) else { continue };
        let lang = jstr(t, &["srclang"]).or_else(|| jstr(t, &["label"])).unwrap_or_else(|| "en".into()).to_lowercase();
        subtitles.entry(lang).or_default().push(Subtitle { url: src, ext: "vtt".into(), name: jstr(t, &["label"]) });
    }
    let duration = jnum(v, &["duration"]).map(|d| d / 1000.0);
    let thumb = jstr(v, &["poster"]).or_else(|| jstr(v, &["thumbnail"]));
    let ts = jstr(v, &["published_at"]).and_then(|t| unix_from_iso(&t));
    Ok(Media {
        id: id.clone(),
        title: jstr(v, &["name"]).unwrap_or_else(|| id.clone()),
        extractor: "brightcove".into(),
        webpage_url: format!("https://players.brightcove.net/{}/{}_{}/index.html?videoId={}", r.account, r.player, r.embed, enc(&id)),
        description: jstr(v, &["description"]).or_else(|| jstr(v, &["long_description"])),
        uploader_id: jstr(v, &["account_id"]),
        duration: duration.filter(|d| *d > 0.0),
        is_live: duration.map(|d| d <= 0.0),
        timestamp: ts,
        upload_date: ts.map(crate::extract::util::date_from_unix),
        tags: v["tags"].as_array().map(|a| a.iter().filter_map(|t| t.as_str().map(str::to_string)).collect()).unwrap_or_default(),
        thumbnail: thumb.clone(),
        thumbnails: thumb.map(|url| vec![Thumbnail { url, width: None, height: None }]).unwrap_or_default(),
        formats,
        subtitles,
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if parse_ref(&unsmuggle_referer(url).0).is_none() && legacy_query(url).is_some() {
        return legacy(http, url).await;
    }
    let (url, embedder) = unsmuggle_referer(url);
    let r = parse_ref(&url).ok_or_else(|| ExtractError::unsupported(&url))?;
    let api = format!("https://edge.api.brightcove.com/playback/v1/accounts/{}/{}s/{}", r.account, r.kind, enc(&r.id));
    let cache_key = format!("{}_{}", r.account, r.player);
    let mut headers: BTreeMap<String, String> = BTreeMap::new();
    if let Some(page) = &embedder {
        headers.insert("Referer".into(), page.clone());
        if let Some(o) = crate::extract::util::origin(page) {
            headers.insert("Origin".into(), o);
        }
    }
    let mut data = Value::Null;
    for attempt in 0..2 {
        let cached = key_cache().lock().unwrap().get(&cache_key).cloned();
        let pk = match cached {
            Some(k) if attempt == 0 => k,
            _ => {
                let k = policy_key(http, &r).await?;
                key_cache().lock().unwrap().insert(cache_key.clone(), k.clone());
                k
            }
        };
        let accept = format!("application/json;pk={pk}");
        let mut h: Vec<(&str, &str)> = headers.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        h.push(("Accept", &accept));
        let (status, body) = http.get_json_status(&api, &h).await?;
        if status < 400 {
            data = body;
            break;
        }
        let err = body.as_array().and_then(|a| a.first()).cloned().unwrap_or(body);
        let code = jstr(&err, &["error_code"]).unwrap_or_default();
        let msg = jstr(&err, &["message"]).unwrap_or_else(|| code.clone());
        if jstr(&err, &["error_subcode"]).as_deref() == Some("CLIENT_GEO") {
            return Err(ExtractError::new("GEO_BLOCKED", format!("Brightcove: {msg} (try --proxy)")));
        }
        if code == "INVALID_POLICY_KEY" && attempt == 0 {
            key_cache().lock().unwrap().remove(&cache_key);
            continue;
        }
        return Err(ExtractError::unavailable(format!("Brightcove: {msg}")));
    }
    if r.kind == "playlist" {
        let entries = data["videos"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| {
                let id = jstr(v, &["id"])?;
                Some(Entry {
                    url: format!("https://players.brightcove.net/{}/{}_{}/index.html?videoId={id}", r.account, r.player, r.embed),
                    id: Some(id),
                    title: jstr(v, &["name"]),
                    duration: jnum(v, &["duration"]).map(|d| d / 1000.0),
                    uploader: None,
                })
            })
            .collect();
        return Ok(Extracted::Playlist(Playlist {
            id: r.id.clone(),
            title: jstr(&data, &["name"]).unwrap_or_else(|| r.id.clone()),
            extractor: "brightcove".into(),
            webpage_url: url.clone(),
            uploader: None,
            entries,
        }));
    }
    Ok(Extracted::Video(media_from(&data, &r, &headers)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn refs_and_sources() {
        let r = parse_ref("http://players.brightcove.net/929656772001/e41d32dc-ec74-459e-a845-6c69f7b724ea_default/index.html?videoId=4463358922001").unwrap();
        assert_eq!((r.account.as_str(), r.player.as_str(), r.embed.as_str(), r.kind, r.id.as_str()), ("929656772001", "e41d32dc-ec74-459e-a845-6c69f7b724ea", "default", "video", "4463358922001"));
        let r = parse_ref("https://players.brightcove.net/1752604059001/S13cJdUBz_default/index.html?playlistId=5718313430001").unwrap();
        assert_eq!(r.kind, "playlist");
        assert_eq!(parse_ref("http://players.brightcove.net/3910869709001/21519b5c_default/index.html?videoId=ref:7069442").unwrap().id, "ref:7069442");
        assert!(parse_ref("https://players.brightcove.net/123/abc_default/index.min.js").is_none());
        let v = json!({"id":"1","name":"Clip","duration":61000,"published_at":"2018-01-24T14:39:58.177Z","sources":[
            {"src":"http://x/a.m3u8","type":"application/x-mpegURL"},{"src":"https://x/a.m3u8","type":"application/x-mpegURL"},
            {"src":"https://x/a.mpd","type":"application/dash+xml","key_systems":{"com.widevine.alpha":{}}},
            {"src":"https://x/a.mp4","container":"MP4","avg_bitrate":1200000,"width":1280,"height":720,"codec":"H264","size":5}],
            "text_tracks":[{"kind":"captions","src":"https://x/en.vtt","srclang":"en"},{"kind":"thumbnails","src":"https://x/t.vtt"}]});
        let m = media_from(&v, &r, &BTreeMap::new()).unwrap();
        let ids: Vec<_> = m.formats.iter().map(|f| f.format_id.as_str()).collect();
        assert_eq!(ids, vec!["hls-0", "http-1200k-720p"]);
        assert_eq!(m.duration, Some(61.0));
        assert_eq!(m.upload_date.as_deref(), Some("20180124"));
        assert_eq!(m.subtitles.len(), 1);
        let drm = json!({"id":"2","sources":[{"src":"https://x/a.mpd","type":"application/dash+xml","key_systems":{"com.widevine.alpha":{}}}]});
        assert_eq!(media_from(&drm, &r, &BTreeMap::new()).unwrap_err().code, "DRM_PROTECTED");
    }

    #[test]
    fn legacy_links() {
        let q = legacy_query("http://c.brightcove.com/services/viewer/htmlFederated?playerID=1654948606001&flashID=myExperience&%40videoPlayer=2371591881001").unwrap();
        assert!(q.contains(&("@videoPlayer".into(), "2371591881001".into())));
        let q = legacy_query("http://link.brightcove.com/services/player/bcpid756015033001?bckey=AQ~~,AAAApYJi_Ck~,GxhXCegT1Dp39ilhXuxMJxasUhVNZiil&bctid=2878862109001").unwrap();
        assert!(q.contains(&("@videoPlayer".into(), "2878862109001".into())));
        let key = &q.iter().find(|(k, _)| k == "playerKey").unwrap().1;
        assert_eq!(publisher_from_key(key), Some(710_857_129_001));
        let q = legacy_query("http://c.brightcove.com/services/viewer/federated_f9?&playerID=1265504713001&publisherID=AQ%7E%7E%2CAAABBzUwv1E%7E%2CxP-xFHVUstiMFlNYfvF4G9yFnNaqCw_9&videoID=2750934548001").unwrap();
        assert!(q.contains(&("@videoPlayer".into(), "2750934548001".into())));
        assert!(legacy_query("brightcove:playerID=1&%40videoPlayer=2").is_some());
        assert!(matches("https://link.brightcove.com/services/player/bcpid1722935254001/?bctid=5360463607001&autoStart=false"));
        assert!(!matches("https://www.brightcove.com/en/customers/"));
        assert!(legacy_query("https://players.brightcove.net/1/x_default/index.html?videoId=2").is_none());
    }
}
