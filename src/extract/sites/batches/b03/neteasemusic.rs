//! NetEase Cloud Music (`music.163.com`): songs (stream links from the client's `eapi`, whose request the web/PC client
//! encrypts in the open with a fixed AES key, one per quality level the account may play), MVs, radio programs, and
//! albums, artists, playlists/charts and DJ radios as lists.

use super::common::{cookie, now, rand_u64};
use crate::extract::util::{date_from_unix, jnum, jstr, ju64, meta};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use regex::Regex;
use serde_json::{json, Value};

const API: &str = "http://music.163.com/api/";

/// Quality levels, lowest first (free tier first, then VIP and SVIP).
const LEVELS: &[&str] = &["standard", "higher", "exhigh", "lossless", "hires", "jyeffect", "jymaster", "sky"];

#[derive(Debug, PartialEq)]
enum Kind {
    Song(String),
    Album(String),
    Singer(String),
    List(String),
    Mv(String),
    Program(String),
    DjRadio(String),
}

fn kind(url: &str) -> Option<Kind> {
    static RES: std::sync::OnceLock<Vec<(Regex, fn(String) -> Kind)>> = std::sync::OnceLock::new();
    let res = RES.get_or_init(|| {
        let r = |s: &str| Regex::new(s).unwrap();
        vec![
            (r(r"^https?://(?:y\.)?music\.163\.com/(?:[#m]/)?song\?.*?\bid=([0-9]+)"), Kind::Song as fn(String) -> Kind),
            (r(r"^https?://music\.163\.com/(?:#/)?album\?id=([0-9]+)"), Kind::Album),
            (r(r"^https?://music\.163\.com/(?:#/)?artist\?id=([0-9]+)"), Kind::Singer),
            (r(r"^https?://music\.163\.com/(?:#/)?(?:playlist|discover/toplist)\?id=([0-9]+)"), Kind::List),
            (r(r"^https?://music\.163\.com/(?:#/)?mv\?id=([0-9]+)"), Kind::Mv),
            (r(r"^https?://music\.163\.com/(?:#/)?(?:dj|program)\?id=([0-9]+)"), Kind::Program),
            (r(r"^https?://music\.163\.com/(?:#/)?djradio\?id=([0-9]+)"), Kind::DjRadio),
        ]
    });
    res.iter().find_map(|(re, f)| re.captures(url).map(|c| f(c[1].to_string())))
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn md5_hex(b: &[u8]) -> String {
    use md5::{Digest, Md5};
    Md5::digest(b).iter().map(|x| format!("{x:02x}")).collect()
}

/// The client's `eapi` request body: `params=` + hex of AES-128-ECB (PKCS#7) over path, JSON and their MD5.
fn eapi_params(api_path: &str, request_text: &str) -> String {
    use aes::cipher::{generic_array::GenericArray, BlockEncrypt, KeyInit};
    let digest = md5_hex(format!("nobody{api_path}use{request_text}md5forencrypt").as_bytes());
    let mut data = format!("{api_path}-36cd479b6b5-{request_text}-36cd479b6b5-{digest}").into_bytes();
    let pad = 16 - data.len() % 16;
    data.extend(std::iter::repeat_n(pad as u8, pad));
    let aes = aes::Aes128::new(GenericArray::from_slice(b"e82ckenh8dichen8"));
    let mut out = String::with_capacity(data.len() * 2);
    for chunk in data.chunks(16) {
        let mut b = GenericArray::clone_from_slice(chunk);
        aes.encrypt_block(&mut b);
        out.extend(b.iter().map(|x| format!("{x:02X}")));
    }
    out
}

async fn eapi(http: &Http, path: &str, body: Value) -> Result<Value> {
    let mut header = vec![
        ("osver", "undefined".to_string()),
        ("deviceId", "undefined".into()),
        ("appver", "8.0.0".into()),
        ("versioncode", "140".into()),
        ("mobilename", "undefined".into()),
        ("buildver", "1623435496".into()),
        ("resolution", "1920x1080".into()),
        ("__csrf", String::new()),
        ("os", "pc".into()),
        ("channel", "undefined".into()),
        ("requestId", format!("{}_{:04}", now() * 1000 + rand_u64() % 1000, rand_u64() % 1000)),
    ];
    if let Some(u) = cookie(http, "https://music.163.com/", "MUSIC_U") {
        header.push(("MUSIC_U", u));
    }
    let mut req = body;
    req["header"] = Value::Object(header.iter().map(|(k, v)| (k.to_string(), Value::String(v.clone()))).collect());
    let params = eapi_params(&format!("/api{path}"), &req.to_string());
    let cookie_h = header.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("; ");
    let text = http
        .post_form(
            &format!("https://interface3.music.163.com/eapi{path}"),
            &[("params", &params)],
            &[("Referer", "https://music.163.com"), ("Cookie", &cookie_h)],
        )
        .await?;
    serde_json::from_str(&text).map_err(|e| ExtractError::parse(format!("NetEase eapi{path}: not JSON ({e})")))
}

async fn query_api(http: &Http, endpoint: &str) -> Result<Value> {
    let v = http.get_json(&format!("{API}{endpoint}"), &[("Referer", API)]).await?;
    let code = v["code"].as_i64();
    let msg = jstr(&v, &["message"]).or_else(|| jstr(&v, &["msg"])).unwrap_or_default();
    match code {
        Some(200) => Ok(v),
        Some(-462) => Err(ExtractError::login(format!("NetEase: login required ({msg})"))),
        Some(404) => Err(ExtractError::unavailable(format!("NetEase: not found ({msg})"))),
        c => Err(ExtractError::parse(format!("NetEase: meta info failed: {} {msg}", c.unwrap_or(-1)))),
    }
}

async fn formats(http: &Http, song_id: &str) -> Result<Vec<Format>> {
    let mut out = Vec::new();
    for (rank, level) in LEVELS.iter().enumerate() {
        let v = eapi(http, "/song/enhance/player/url/v1", json!({"ids": format!("[{song_id}]"), "level": level, "encodeType": "flac"})).await?;
        let Some(song) = v["data"].as_array().into_iter().flatten().find(|s| jstr(s, &["url"]).is_some_and(|u| u.starts_with("http"))) else {
            break; // removed, or not licensed where you are
        };
        let actual = jstr(song, &["level"]);
        if let Some(a) = &actual {
            if a != level {
                if matches!(*level, "lossless" | "jymaster") {
                    break; // the account's tier tops out below this
                }
                continue;
            }
        }
        let ext = jstr(song, &["type"]).map(|t| t.to_lowercase()).unwrap_or_else(|| "mp3".into());
        let acodec = match ext.as_str() {
            "m4a" | "aac" => "aac",
            e => e,
        }
        .to_string();
        let mut f = Format::http(level, &jstr(song, &["url"]).unwrap_or_default(), &ext).audio_only(&acodec);
        f.abr = jnum(song, &["br"]).filter(|b| *b > 0.0).map(|b| (b / 1000.0).round());
        f.filesize = ju64(song, &["size"]).filter(|s| *s > 0);
        f.preference = Some(rank as i32);
        out.push(f);
        if actual.is_none() {
            break; // only one level (programs)
        }
    }
    if out.is_empty() {
        return Err(ExtractError::new("GEO_BLOCKED", "NetEase: no media links; the song may be removed, VIP-only or limited to China"));
    }
    Ok(out)
}

fn ms_ts(v: &Value, path: &[&str]) -> Option<i64> {
    jnum(v, path).filter(|t| *t > 0.0).map(|t| (t / 1000.0) as i64)
}

fn names(v: &Value) -> Vec<String> {
    v.as_array().into_iter().flatten().filter_map(|a| jstr(a, &["name"])).collect()
}

fn song_url(id: &str) -> String {
    format!("https://music.163.com/#/song?id={id}")
}

fn entries<'a>(songs: impl Iterator<Item = &'a Value>, page: &str) -> Vec<Entry> {
    songs
        .filter_map(|s| {
            let id = s["id"].as_i64()?.to_string();
            let url = if page == "program" { format!("https://music.163.com/#/program?id={id}") } else { song_url(&id) };
            Some(Entry { url, id: Some(id), title: jstr(s, &["name"]), duration: jnum(s, &["duration"]).or_else(|| jnum(s, &["dt"])).map(|d| d / 1000.0), ..Default::default() })
        })
        .collect()
}

fn playlist(id: &str, title: Option<String>, ex: &str, url: &str, uploader: Option<String>, entries: Vec<Entry>) -> Extracted {
    Extracted::Playlist(Playlist {
        id: id.into(),
        title: title.unwrap_or_else(|| id.into()),
        extractor: ex.into(),
        webpage_url: url.into(),
        uploader,
        entries,
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Song(id) => song(http, &id).await,
        Kind::Mv(id) => mv(http, &id).await,
        Kind::Program(id) => program(http, url, &id).await,
        Kind::Album(id) => album(http, url, &id).await,
        Kind::Singer(id) => {
            let v = query_api(http, &format!("artist/{id}?id={id}")).await?;
            let a = &v["artist"];
            let alias: Vec<String> = std::iter::once(jstr(a, &["trans"])).flatten().chain(a["alias"].as_array().into_iter().flatten().filter_map(|x| x.as_str().map(str::to_string))).collect();
            let name = [jstr(a, &["name"]), (!alias.is_empty()).then(|| alias.join(";"))].into_iter().flatten().collect::<Vec<_>>().join(" - ");
            let e = entries(v["hotSongs"].as_array().into_iter().flatten(), "song");
            Ok(playlist(&id, Some(name).filter(|n| !n.is_empty()), "netease:singer", url, jstr(a, &["name"]), e))
        }
        Kind::List(id) => {
            let v = eapi(http, "/v3/playlist/detail", json!({"id": id, "t": "-1", "n": "500", "s": "0"})).await?;
            let p = &v["playlist"];
            if p.is_null() {
                return Err(ExtractError::unavailable(format!("NetEase: playlist {id} not found ({})", jstr(&v, &["message"]).unwrap_or_default())));
            }
            let mut title = jstr(p, &["name"]);
            if p["specialType"].as_i64() == Some(10) {
                if let (Some(t), Some(ts)) = (&title, ms_ts(p, &["updateTime"])) {
                    let d = date_from_unix(ts);
                    title = Some(format!("{t} {}-{}-{}", &d[..4], &d[4..6], &d[6..]));
                }
            }
            let mut e = entries(p["tracks"].as_array().into_iter().flatten(), "song");
            // `tracks` stops at the first page; the ids list has them all.
            let have: std::collections::HashSet<String> = e.iter().filter_map(|x| x.id.clone()).collect();
            for t in p["trackIds"].as_array().into_iter().flatten() {
                if let Some(tid) = t["id"].as_i64().map(|i| i.to_string()).filter(|i| !have.contains(i)) {
                    e.push(Entry { url: song_url(&tid), id: Some(tid), ..Default::default() });
                }
            }
            Ok(playlist(&id, title, "netease:playlist", url, jstr(p, &["creator", "nickname"]), e))
        }
        Kind::DjRadio(id) => {
            let mut all = Vec::new();
            let mut title = None;
            for page in 0..20 {
                let v = query_api(http, &format!("dj/program/byradio?asc=false&limit=1000&radioId={id}&offset={}", page * 1000)).await?;
                let progs = v["programs"].as_array().cloned().unwrap_or_default();
                if title.is_none() {
                    title = jstr(&v, &["programs", "0", "radio", "name"]);
                }
                all.extend(entries(progs.iter(), "program"));
                if v["more"].as_bool() != Some(true) || progs.is_empty() {
                    break;
                }
            }
            Ok(playlist(&id, title, "netease:djradio", url, None, all))
        }
    }
}

async fn song(http: &Http, id: &str) -> Result<Extracted> {
    let v = query_api(http, &format!("song/detail?id={id}&ids=%5B{id}%5D")).await?;
    let info = &v["songs"][0];
    if info.is_null() {
        return Err(ExtractError::unavailable(format!("NetEase: song {id} not found")));
    }
    let formats = formats(http, id).await?;
    let lyrics = query_api(http, &format!("song/lyric?id={id}&lv=-1&tv=-1")).await.ok();
    let lrc = lyrics.as_ref().and_then(|l| jstr(l, &["lrc", "lyric"])).filter(|l| l != "[99:00.00]纯音乐，请欣赏\n");
    let artists = names(&info["artists"]);
    let ts = ms_ts(info, &["album", "publishTime"]);
    Ok(Extracted::Video(Media {
        id: id.into(),
        title: jstr(info, &["name"]).unwrap_or_else(|| id.into()),
        extractor: "netease:song".into(),
        webpage_url: song_url(id),
        uploader: (!artists.is_empty()).then(|| artists.join(", ")),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnail: jstr(info, &["album", "picUrl"]),
        duration: jnum(info, &["duration"]).map(|d| d / 1000.0),
        playlist: jstr(info, &["album", "name"]),
        description: lrc,
        formats,
        ..Default::default()
    }))
}

async fn mv(http: &Http, id: &str) -> Result<Extracted> {
    let v = query_api(http, &format!("mv/detail?id={id}&type=mp4")).await?;
    let d = &v["data"];
    let mut formats: Vec<Format> = d["brs"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(res, u)| {
            let mut f = Format::http(&format!("{res}p"), u.as_str()?, "mp4");
            f.height = res.parse().ok();
            Some(f)
        })
        .collect();
    formats.sort_by_key(|f| f.height);
    if formats.is_empty() {
        return Err(ExtractError::unavailable(format!("NetEase: MV {id} has no streams")));
    }
    let artists = names(&d["artists"]);
    Ok(Extracted::Video(Media {
        id: id.into(),
        title: jstr(d, &["name"]).unwrap_or_else(|| id.into()),
        extractor: "netease:mv".into(),
        webpage_url: format!("https://music.163.com/#/mv?id={id}"),
        uploader: if artists.is_empty() { jstr(d, &["artistName"]) } else { Some(artists.join(", ")) },
        description: jstr(d, &["desc"]).or_else(|| jstr(d, &["briefDesc"])),
        upload_date: jstr(d, &["publishTime"]).map(|t| t.replace('-', "")).filter(|t| t.len() == 8),
        thumbnail: jstr(d, &["cover"]),
        duration: jnum(d, &["duration"]).map(|x| x / 1000.0),
        view_count: ju64(d, &["playCount"]),
        like_count: ju64(d, &["likeCount"]),
        formats,
        ..Default::default()
    }))
}

async fn program(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let v = query_api(http, &format!("dj/program/detail?id={id}")).await?;
    let p = &v["program"];
    let main = &p["mainSong"];
    let songs = p["songs"].as_array().filter(|s| !s.is_empty());
    if let Some(songs) = songs {
        let e = entries(std::iter::once(main).chain(songs.iter()), "song");
        return Ok(playlist(id, jstr(p, &["name"]), "netease:program", url, jstr(p, &["dj", "nickname"]), e));
    }
    let song_id = main["id"].as_i64().ok_or_else(|| ExtractError::unavailable(format!("NetEase: program {id} has no audio")))?.to_string();
    let formats = formats(http, &song_id).await?;
    let ts = ms_ts(p, &["createTime"]);
    Ok(Extracted::Video(Media {
        id: song_id,
        title: jstr(p, &["name"]).unwrap_or_else(|| id.into()),
        extractor: "netease:program".into(),
        webpage_url: format!("https://music.163.com/#/program?id={id}"),
        description: jstr(p, &["description"]),
        uploader: jstr(p, &["dj", "brand"]).or_else(|| jstr(p, &["dj", "nickname"])),
        thumbnail: jstr(p, &["coverUrl"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jnum(main, &["duration"]).map(|d| d / 1000.0),
        formats,
        ..Default::default()
    }))
}

async fn album(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let page = http.get_text(&format!("https://music.163.com/album?id={id}"), &[("Referer", "https://music.163.com/")]).await.map(|(_, p)| p).unwrap_or_default();
    let re = Regex::new(r#"(?s)<textarea[^>]+\bid="song-list-pre-data"[^>]*>(.*?)</textarea>"#).unwrap();
    let songs: Option<Value> = re.captures(&page).and_then(|c| serde_json::from_str(&crate::extract::util::html_unescape(&c[1])).ok());
    if let Some(songs) = songs {
        let e = entries(songs.as_array().into_iter().flatten(), "song");
        let uploader = jstr(&songs, &["0", "artists", "0", "name"]);
        return Ok(playlist(id, meta(&page, &["og:title"]), "netease:album", url, uploader, e));
    }
    // Outside China the page comes without its song list: the client API has it.
    let v = eapi(http, &format!("/v1/album/{id}"), json!({})).await?;
    let songs = v["songs"].as_array().filter(|s| !s.is_empty()).ok_or_else(|| ExtractError::unavailable(format!("NetEase: album {id} not found")))?;
    let e = entries(songs.iter(), "song");
    let title = jstr(&v, &["album", "name"]).or_else(|| jstr(&songs[0], &["al", "name"]));
    let uploader = jstr(&v, &["album", "artist", "name"]).or_else(|| jstr(&songs[0], &["ar", "0", "name"]));
    Ok(playlist(id, title, "netease:album", url, uploader, e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds() {
        assert_eq!(kind("http://music.163.com/#/song?id=548648087"), Some(Kind::Song("548648087".into())));
        assert_eq!(kind("https://y.music.163.com/m/song?app_version=8.8.45&id=95670&uct2=sKnvS4"), Some(Kind::Song("95670".into())));
        assert_eq!(kind("https://music.163.com/song?id=29822014"), Some(Kind::Song("29822014".into())));
        assert_eq!(kind("https://music.163.com/#/album?id=133153666"), Some(Kind::Album("133153666".into())));
        assert_eq!(kind("http://music.163.com/#/artist?id=10559"), Some(Kind::Singer("10559".into())));
        assert_eq!(kind("http://music.163.com/#/playlist?id=79177352"), Some(Kind::List("79177352".into())));
        assert_eq!(kind("http://music.163.com/#/discover/toplist?id=3733003"), Some(Kind::List("3733003".into())));
        assert_eq!(kind("https://music.163.com/#/mv?id=10958064"), Some(Kind::Mv("10958064".into())));
        assert_eq!(kind("http://music.163.com/#/program?id=10109055"), Some(Kind::Program("10109055".into())));
        assert_eq!(kind("https://music.163.com/#/dj?id=3706179315"), Some(Kind::Program("3706179315".into())));
        assert_eq!(kind("http://music.163.com/#/djradio?id=42"), Some(Kind::DjRadio("42".into())));
        assert_eq!(kind("https://music.163.com/#/discover"), None);
    }

    #[test]
    fn eapi_matches_ytdlp() {
        // yt-dlp's NetEaseMusicBaseIE._create_eapi_cipher for the same path and text.
        let p = eapi_params("/api/song/enhance/player/url/v1", r#"{"ids":"[1]","level":"standard"}"#);
        assert_eq!(p, EAPI_EXPECTED);
    }

    const EAPI_EXPECTED: &str = "FA90B329E9614F79E79598F37DC2EDB487F00D1BC4C9B24CD57E6C318B9073569338432CD7D98D1A3626E997A2C53121F2652556B9CAA141000D39A0C1D1AE12317F2B9E9ED1864F44D1D6A14668C078B8932DE8811372CC0A101C6E1850331A25659182F2FF2A0A1F2071E68CFF3C7CD5625E2FACE01B3EB523FBCBEF2F7274";
}
