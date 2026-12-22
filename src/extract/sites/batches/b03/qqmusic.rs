//! QQ Music (`y.qq.com/n/ryqq/...`): songs (the stream links the web player asks `musicu.fcg` for, in each quality the
//! account may play), MVs, and albums, playlists, singers and charts as lists of songs.

use super::common::{cookie, get_json_retry, get_text_retry, js_after, post_json_retry, rand_u64};
use crate::extract::util::{base64_decode, date_from_unix, host, jstr, ju64, path_parts, url_join};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::{json, Value};

const SITE: &str = "https://y.qq.com/";

/// (file prefix, format id, extension, abr, preference), best first.
const FORMATS: &[(&str, &str, &str, f64, i32)] = &[
    ("F000", "flac", "flac", 0.0, 60),
    ("A000", "ape", "ape", 0.0, 50),
    ("M800", "320mp3", "mp3", 320.0, 40),
    ("M500", "128mp3", "mp3", 128.0, 30),
    ("C400", "96aac", "m4a", 96.0, 20),
    ("C200", "48aac", "m4a", 48.0, 20),
];

#[derive(Debug, PartialEq)]
enum Kind {
    Song(String),
    Mv(String),
    Album(String),
    Playlist(String),
    Singer(String),
    Toplist(String),
}

fn kind(url: &str) -> Option<Kind> {
    if host(url) != "y.qq.com" {
        return None;
    }
    let p = path_parts(url);
    let (n, ryqq, k, id) = (p.first()?, p.get(1)?, p.get(2)?, p.get(3)?);
    if n != "n" || ryqq != "ryqq" || id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric()) {
        return None;
    }
    let numeric = id.chars().all(|c| c.is_ascii_digit());
    let id = id.clone();
    Some(match k.as_str() {
        "songDetail" => Kind::Song(id),
        "mv" => Kind::Mv(id),
        "albumDetail" => Kind::Album(id),
        "singer" => Kind::Singer(id),
        "playlist" if numeric => Kind::Playlist(id),
        "toplist" if numeric => Kind::Toplist(id),
        _ => return None,
    })
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn uin(http: &Http) -> u64 {
    cookie(http, SITE, "uin").and_then(|u| u.trim_start_matches('o').parse().ok()).unwrap_or(0)
}

async fn fcu(http: &Http, req: Value) -> Result<Value> {
    let mut body = json!({"comm": {"cv": 0, "ct": 24, "format": "json", "uin": uin(http)}});
    if let (Some(b), Value::Object(r)) = (body.as_object_mut(), req) {
        b.extend(r);
    }
    post_json_retry(http, "https://u.y.qq.com/cgi-bin/musicu.fcg", &body, &[("Referer", SITE)]).await
}

async fn init_data(http: &Http, url: &str) -> Value {
    match get_text_retry(http, url, &[]).await {
        Ok((_, page)) => js_after(&page, r"window\.__INITIAL_DATA__\s*=").unwrap_or_default(),
        Err(_) => Value::Null,
    }
}

fn song_url(mid: &str) -> String {
    format!("https://y.qq.com/n/ryqq/songDetail/{mid}")
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Song(mid) => song(http, url, &mid).await,
        Kind::Mv(id) => mv(http, &id).await,
        Kind::Album(mid) => album(http, &mid).await,
        Kind::Playlist(id) => playlist(http, url, &id).await,
        Kind::Singer(mid) => singer(http, url, &mid).await,
        Kind::Toplist(id) => toplist(http, &id).await,
    }
}

/// The web player's random guest id (`m_r_GetRUin` in top_player.js).
fn ruin() -> u64 {
    let ms = (super::common::now() * 1000 + (rand_u64() % 1000)) % 1000;
    ((rand_u64() % 2_147_483_647) * ms) % 10_000_000_000
}

async fn song(http: &Http, url: &str, mid: &str) -> Result<Extracted> {
    let init = init_data(http, url).await;
    let info = fcu(http, json!({"info": {
        "module": "music.pf_song_detail_svr", "method": "get_song_detail_yqq",
        "param": {"song_mid": mid, "song_type": 0},
    }}))
    .await?;
    let track = &info["info"]["data"]["track_info"];
    if track.is_null() || jstr(track, &["mid"]).is_none() {
        return Err(ExtractError::unavailable(format!("QQ Music: song {mid} not found")));
    }
    let media_mid = jstr(track, &["file", "media_mid"]).ok_or_else(|| ExtractError::parse("QQ Music: song without a media id"))?;
    let n = FORMATS.len();
    let data = fcu(http, json!({
        "req_1": {"module": "vkey.GetVkeyServer", "method": "CgiGetVkey", "param": {
            "guid": ruin().to_string(),
            "songmid": vec![mid; n],
            "songtype": vec![0; n],
            "uin": uin(http).to_string(),
            "loginflag": 1,
            "platform": "20",
            "filename": FORMATS.iter().map(|f| format!("{}{media_mid}.{}", f.0, f.2)).collect::<Vec<_>>(),
        }},
        "req_2": {"module": "music.musichallSong.PlayLyricInfo", "method": "GetPlayLyricInfo", "param": {"songMID": mid}},
    }))
    .await?;
    let code = data["req_1"]["code"].as_i64();
    if code != Some(0) {
        return Err(ExtractError::parse(format!("QQ Music: format info failed, error code {}", code.unwrap_or(-1))));
    }
    let mut formats = Vec::new();
    for mi in data["req_1"]["data"]["midurlinfo"].as_array().into_iter().flatten() {
        let purl = jstr(mi, &["purl"]).unwrap_or_default();
        if purl.is_empty() || jstr(mi, &["songmid"]).as_deref() != Some(mid) {
            continue;
        }
        let fname = jstr(mi, &["filename"]).unwrap_or_default();
        let Some(&(_, id, ext, abr, pref)) = FORMATS.iter().find(|f| fname.starts_with(f.0)) else { continue };
        let mut f = Format::http(id, &url_join("https://dl.stream.qqmusic.qq.com/", &purl), ext).audio_only(match ext {
            "m4a" => "aac",
            e => e,
        });
        f.abr = (abr > 0.0).then_some(abr);
        f.preference = Some(pref);
        f.filesize = ju64(track, &["file", &format!("size_{id}")]).filter(|s| *s > 0);
        formats.push(f);
    }
    if formats.is_empty() {
        let logged_in = uin(http) != 0 && cookie(http, SITE, "fqm_pvqid").is_some();
        return Err(if logged_in {
            ExtractError::unavailable("QQ Music: this song can't be played on your account (premium only or not licensed in your region)")
        } else {
            ExtractError::login("QQ Music: this song is not free to stream here; pass --cookies of a signed-in y.qq.com session")
        });
    }
    let lrc = jstr(&data, &["req_2", "data", "lyric"]).and_then(|l| base64_decode(&l)).and_then(|b| String::from_utf8(b).ok()).filter(|l| !l.trim().is_empty());
    let detail = &init["detail"];
    let mut desc: Vec<String> =
        detail["info"]["intro"]["content"].as_array().into_iter().flatten().filter_map(|c| jstr(c, &["value"])).take(1).collect();
    if let Some(l) = &lrc {
        desc.push(l.clone());
    }
    let release = jstr(track, &["time_public"]).map(|d| d.replace('-', "")).filter(|d| d.len() == 8);
    let singers: Vec<String> = track["singer"].as_array().into_iter().flatten().filter_map(|s| jstr(s, &["name"])).collect();
    Ok(Extracted::Video(Media {
        id: mid.to_string(),
        title: jstr(track, &["title"]).unwrap_or_else(|| mid.to_string()),
        extractor: "qqmusic".into(),
        webpage_url: song_url(mid),
        uploader: (!singers.is_empty()).then(|| singers.join(", ")),
        upload_date: release,
        duration: ju64(track, &["interval"]).map(|d| d as f64),
        description: (!desc.is_empty()).then(|| desc.join("\n")),
        thumbnail: jstr(detail, &["picurl"]).map(|u| crate::extract::util::abs_url(&u)),
        tags: detail["info"]["genre"]["content"].as_array().into_iter().flatten().filter_map(|c| jstr(c, &["value"])).collect(),
        playlist: jstr(track, &["album", "title"]),
        formats,
        ..Default::default()
    }))
}

async fn mv(http: &Http, id: &str) -> Result<Extracted> {
    let v = fcu(http, json!({
        "mvInfo": {"module": "music.video.VideoData", "method": "get_video_info_batch", "param": {
            "vidlist": [id],
            "required": ["vid", "type", "sid", "cover_pic", "duration", "singers", "video_pay", "hint", "code", "msg",
                         "name", "desc", "playcnt", "pubdate", "play_forbid_reason"],
        }},
        "mvUrl": {"module": "music.stream.MvUrlProxy", "method": "GetMvUrls", "param": {"vids": [id]}},
    }))
    .await?;
    let info = &v["mvInfo"]["data"][id];
    if info["play_forbid_reason"].as_i64() == Some(3) {
        return Err(ExtractError::new("GEO_BLOCKED", "QQ Music: this MV is not available in your country"));
    }
    let mut formats = Vec::new();
    for m in v["mvUrl"]["data"][id]["mp4"].as_array().into_iter().flatten() {
        let Some(u) = jstr(m, &["freeflow_url", "0"]) else { continue };
        let fid = jstr(m, &["newFileType"]).unwrap_or_else(|| format!("mp4-{}", formats.len()));
        let mut f = Format::http(&fid, &u, "mp4");
        f.filesize = ju64(m, &["fileSize"]).filter(|s| *s > 0);
        formats.push(f);
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable(format!("QQ Music: MV {id} has no playable stream")));
    }
    let ts = ju64(info, &["pubdate"]).filter(|t| *t > 0).map(|t| t as i64);
    let singers: Vec<String> = info["singers"].as_array().into_iter().flatten().filter_map(|s| jstr(s, &["name"])).collect();
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title: jstr(info, &["name"]).unwrap_or_else(|| id.to_string()),
        extractor: "qqmusic:mv".into(),
        webpage_url: format!("https://y.qq.com/n/ryqq/mv/{id}"),
        description: jstr(info, &["desc"]),
        thumbnail: jstr(info, &["cover_pic"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: ju64(info, &["duration"]).map(|d| d as f64),
        uploader: (!singers.is_empty()).then(|| singers.join(", ")),
        view_count: ju64(info, &["playcnt"]),
        formats,
        ..Default::default()
    }))
}

fn song_entries<'a>(songs: impl Iterator<Item = &'a Value>) -> Vec<Entry> {
    songs
        .filter_map(|s| {
            let mid = jstr(s, &["songmid"]).or_else(|| jstr(s, &["mid"]))?;
            Some(Entry { url: song_url(&mid), id: Some(mid), title: jstr(s, &["songname"]).or_else(|| jstr(s, &["title"])), ..Default::default() })
        })
        .collect()
}

fn list(id: &str, title: Option<String>, extractor: &str, url: String, entries: Vec<Entry>) -> Extracted {
    Extracted::Playlist(Playlist { id: id.to_string(), title: title.unwrap_or_else(|| id.to_string()), extractor: extractor.into(), webpage_url: url, uploader: None, entries })
}

async fn album(http: &Http, mid: &str) -> Result<Extracted> {
    let v = get_json_retry(http, &format!("https://i.y.qq.com/v8/fcg-bin/fcg_v8_album_info_cp.fcg?albummid={mid}&format=json"), &[("Referer", SITE)]).await?;
    let d = &v["data"];
    if d.is_null() {
        return Err(ExtractError::unavailable(format!("QQ Music: album {mid} not found")));
    }
    let entries = song_entries(d["list"].as_array().into_iter().flatten());
    Ok(list(mid, jstr(d, &["name"]), "qqmusic:album", format!("https://y.qq.com/n/ryqq/albumDetail/{mid}"), entries))
}

async fn toplist(http: &Http, id: &str) -> Result<Extracted> {
    let v = get_json_retry(http, &format!("https://i.y.qq.com/v8/fcg-bin/fcg_v8_toplist_cp.fcg?type=toplist&topid={id}&format=json"), &[("Referer", SITE)]).await?;
    let entries = song_entries(v["songlist"].as_array().into_iter().flatten().map(|s| &s["data"]));
    let title = [jstr(&v, &["topinfo", "ListName"]), jstr(&v, &["update_time"])].into_iter().flatten().collect::<Vec<_>>().join(" ");
    Ok(list(id, Some(title).filter(|t| !t.is_empty()), "qqmusic:toplist", format!("https://y.qq.com/n/ryqq/toplist/{id}"), entries))
}

async fn playlist(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let api = format!(
        "https://i.y.qq.com/qzone-music/fcg-bin/fcg_ucc_getcdinfo_byids_cp.fcg?type=1&json=1&utf8=1&onlysong=0&disstid={id}"
    );
    let (_, text) = get_text_retry(http, &api, &[("Referer", url)]).await?;
    // JSONP: `jsonCallback({...})`.
    let body = text.trim();
    let body = body.find('(').filter(|_| !body.starts_with('{')).map(|i| body[i + 1..].trim_end_matches([')', ';'])).unwrap_or(body);
    let v: Value = serde_json::from_str(body).map_err(|e| ExtractError::parse(format!("QQ Music playlist: {e}")))?;
    let cd = &v["cdlist"][0];
    if cd.is_null() {
        return Err(ExtractError::unavailable(format!(
            "QQ Music: playlist {id} unavailable ({})",
            jstr(&v, &["msg"]).or_else(|| jstr(&v, &["code"])).unwrap_or_default()
        )));
    }
    let entries = song_entries(cd["songlist"].as_array().into_iter().flatten());
    let mut pl = list(id, jstr(cd, &["dissname"]), "qqmusic:playlist", format!("https://y.qq.com/n/ryqq/playlist/{id}"), entries);
    if let Extracted::Playlist(p) = &mut pl {
        p.uploader = jstr(cd, &["nickname"]);
    }
    Ok(pl)
}

async fn singer(http: &Http, url: &str, mid: &str) -> Result<Extracted> {
    let init = init_data(http, url).await;
    const PAGE: usize = 50;
    let mut entries = Vec::new();
    for page in 0..40 {
        let v = fcu(http, json!({"req_1": {
            "module": "music.web_singer_info_svr", "method": "get_singer_detail_info",
            "param": {"sort": 5, "singermid": mid, "sin": page * PAGE, "num": PAGE},
        }}))
        .await?;
        let d = &v["req_1"]["data"];
        let got = song_entries(d["songlist"].as_array().into_iter().flatten());
        let n = got.len();
        entries.extend(got);
        let total = ju64(d, &["total_song"]).map(|t| t as usize);
        if n < PAGE || total.is_some_and(|t| entries.len() >= t) {
            break;
        }
    }
    let title = jstr(&init, &["singerDetail", "basic_info", "name"]);
    let mut pl = list(mid, title.clone(), "qqmusic:singer", format!("https://y.qq.com/n/ryqq/singer/{mid}"), entries);
    if let Extracted::Playlist(p) = &mut pl {
        p.uploader = title;
    }
    Ok(pl)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds() {
        assert_eq!(kind("https://y.qq.com/n/ryqq/songDetail/004Ti8rT003TaZ"), Some(Kind::Song("004Ti8rT003TaZ".into())));
        assert_eq!(kind("https://y.qq.com/n/ryqq/mv/002Vsarh3SVU8K"), Some(Kind::Mv("002Vsarh3SVU8K".into())));
        assert_eq!(kind("https://y.qq.com/n/ryqq/albumDetail/000gXCTb2AhRR1"), Some(Kind::Album("000gXCTb2AhRR1".into())));
        assert_eq!(kind("https://y.qq.com/n/ryqq/playlist/1374105607"), Some(Kind::Playlist("1374105607".into())));
        assert_eq!(kind("https://y.qq.com/n/ryqq/singer/001BLpXF2DyJe2"), Some(Kind::Singer("001BLpXF2DyJe2".into())));
        assert_eq!(kind("https://y.qq.com/n/ryqq/toplist/123"), Some(Kind::Toplist("123".into())));
        assert_eq!(kind("https://y.qq.com/n/ryqq/toplist/abc"), None);
        assert_eq!(kind("https://y.qq.com/"), None);
        assert_eq!(kind("https://v.qq.com/n/ryqq/mv/x"), None);
    }
}
