//! Bilibili videos (`bilibili.com/video/BV...`, `/video/av<n>`, `b23.tv` short links): the page's `__playinfo__` (or
//! the playurl API when the page lacks it) gives separate DASH video and audio files, joined after the download.
//! Without a signed-in session (`--cookies`) Bilibili serves up to 480p or 720p.
//!
//! Also: anime and film episodes (`bangumi/play/ep<id>`; paid or premium-only ones answer `LOGIN_REQUIRED`), seasons and
//! shows (`bangumi/play/ss<id>`, `bangumi/media/md<id>`), courses (`cheese/play/ep|ss<id>`), audio tracks and albums
//! (`audio/au|am<id>`), and as playlists an uploader's videos and audio (`space.bilibili.com/<mid>[/video|/audio]`,
//! through the web app's signed `wbi` API), collections and series (`/lists/<sid>`), favourites, watch-later, play lists
//! (`bilibili.com/list/<id>`), posts sharing a video (`t.bilibili.com/<id>`), festival pages and the embed player.

use crate::extract::util::{date_from_unix, host, jnum, jstr, json_after, path_parts, query_param};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;

const REFERER: &str = "https://www.bilibili.com/";

pub fn matches(url: &str) -> bool {
    host(url) == "b23.tv" || page(url).is_some()
}

/// The kinds of Bilibili page dx reads.
#[derive(Debug, PartialEq)]
enum Page {
    Video,
    /// A festival page playing one video: its `bvid`.
    Festival(String),
    /// An anime/film episode (`bangumi/play/ep<id>`).
    Bangumi(String),
    /// A show's page (`bangumi/media/md<id>`).
    BangumiMedia(String),
    /// A season (`bangumi/play/ss<id>`).
    BangumiSeason(String),
    /// A course episode (`cheese/play/ep<id>`).
    Cheese(String),
    CheeseSeason(String),
    /// An uploader's videos (`space.bilibili.com/<mid>[/video]`).
    SpaceVideo(String),
    SpaceAudio(String),
    /// (uploader, collection id)
    Collection(String, String),
    /// (uploader, series id)
    Series(String, String),
    Favorites(String),
    Watchlater,
    /// A play list (`bilibili.com/list/<id>`, `medialist/play/<id>`).
    Medialist(String),
    Category(String, String),
    Audio(String),
    AudioAlbum(String),
    /// The embeddable player (`player.bilibili.com/player.html?aid=`): the video's link.
    Player(String),
    /// A post (`t.bilibili.com/<id>`, `bilibili.com/opus/<id>`) that shares a video.
    Dynamic(String),
}

fn page(url: &str) -> Option<Page> {
    let h = host(url);
    let p = path_parts(url);
    let p: Vec<&str> = p.iter().map(String::as_str).collect();
    let num = |s: &str| (!s.is_empty() && s.chars().all(|c| c.is_ascii_digit())).then(|| s.to_string());
    let after = |s: &str, prefix: &str| s.strip_prefix(prefix).and_then(num);
    match h.as_str() {
        "bilibili.com" => match p.as_slice() {
            ["video", id, ..] if id.len() > 2 && matches!(&id[..2], "BV" | "bv" | "Bv" | "bV" | "av" | "AV" | "Av" | "aV") => Some(Page::Video),
            ["festival", _] => query_param(url, "bvid").filter(|b| b.len() > 2 && b[..2].eq_ignore_ascii_case("bv")).map(Page::Festival),
            ["bangumi", "play", x] => after(x, "ep").map(Page::Bangumi).or_else(|| after(x, "ss").map(Page::BangumiSeason)),
            ["bangumi", "media", x] => after(x, "md").map(Page::BangumiMedia),
            ["cheese", "play", x] => after(x, "ep").map(Page::Cheese).or_else(|| after(x, "ss").map(Page::CheeseSeason)),
            ["medialist", "detail", x] => after(x, "ml").map(Page::Favorites),
            ["watchlater"] => Some(Page::Watchlater),
            ["list", id] | ["medialist", "play", id] if id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') => Some(Page::Medialist(id.to_string())),
            ["v", cat, sub] if cat.chars().all(|c| c.is_ascii_alphabetic()) && sub.chars().all(|c| c.is_ascii_alphabetic()) => {
                Some(Page::Category(cat.to_string(), sub.to_string()))
            }
            ["audio", x] => after(x, "au").map(Page::Audio).or_else(|| after(x, "am").map(Page::AudioAlbum)),
            ["opus", id] => num(id).map(Page::Dynamic),
            _ => None,
        },
        "t.bilibili.com" => match p.as_slice() {
            [id] => num(id).map(Page::Dynamic),
            _ => None,
        },
        "player.bilibili.com" if p.as_slice() == ["player.html"] => query_param(url, "aid")
            .and_then(|a| num(&a))
            .map(|a| format!("av{a}"))
            .or_else(|| query_param(url, "bvid").filter(|b| b.starts_with("BV")))
            .map(Page::Player),
        "space.bilibili.com" => {
            let mid = num(p.first()?)?;
            match &p[1..] {
                [] | ["video"] | ["upload", "video"] => Some(Page::SpaceVideo(mid)),
                ["audio"] | ["upload", "audio"] => Some(Page::SpaceAudio(mid)),
                ["lists", sid] => {
                    let sid = num(sid)?;
                    Some(if query_param(url, "type").as_deref() == Some("series") { Page::Series(mid, sid) } else { Page::Collection(mid, sid) })
                }
                ["channel", "collectiondetail"] => query_param(url, "sid").and_then(|s| num(&s)).map(|s| Page::Collection(mid, s)),
                ["channel", "seriesdetail"] => query_param(url, "sid").and_then(|s| num(&s)).map(|s| Page::Series(mid, s)),
                ["favlist"] => query_param(url, "fid").and_then(|s| num(&s)).map(Page::Favorites),
                _ => None,
            }
        }
        _ => None,
    }
}

fn dash_formats(data: &Value) -> Vec<Format> {
    let dash = &data["dash"];
    let notes: std::collections::HashMap<u64, String> = data["accept_quality"]
        .as_array()
        .into_iter()
        .flatten()
        .zip(data["accept_description"].as_array().into_iter().flatten())
        .filter_map(|(q, d)| Some((q.as_u64()?, d.as_str()?.to_string())))
        .collect();
    let link = |s: &Value| jstr(s, &["baseUrl"]).or_else(|| jstr(s, &["base_url"]));
    let mut out = Vec::new();
    for v in dash["video"].as_array().into_iter().flatten() {
        let Some(u) = link(v) else { continue };
        let qn = jnum(v, &["id"]).unwrap_or(0.0) as u64;
        let codecs = jstr(v, &["codecs"]).unwrap_or_default();
        let mut f = Format::http(&format!("{qn}-{}", codecs.split('.').next().unwrap_or("v")), &u, "mp4").header("Referer", REFERER);
        f.vcodec = Some(codecs);
        f.acodec = Some("none".into());
        f.width = jnum(v, &["width"]).map(|x| x as u32);
        f.height = jnum(v, &["height"]).map(|x| x as u32);
        f.fps = jstr(v, &["frameRate"]).or_else(|| jstr(v, &["frame_rate"])).and_then(|r| r.parse().ok());
        f.tbr = jnum(v, &["bandwidth"]).map(|b| b / 1000.0);
        f.format_note = notes.get(&qn).cloned();
        out.push(f);
    }
    let audio = dash["audio"].as_array().into_iter().flatten().chain(dash["dolby"]["audio"].as_array().into_iter().flatten());
    for a in audio.chain(std::iter::once(&dash["flac"]["audio"]).filter(|a| a.is_object())) {
        let Some(u) = link(a) else { continue };
        let codecs = jstr(a, &["codecs"]).unwrap_or_else(|| "mp4a.40.2".into());
        let ext = if codecs.starts_with("fLaC") || codecs.starts_with("flac") { "flac" } else { "m4a" };
        let mut f = Format::http(&format!("{}", jnum(a, &["id"]).unwrap_or(0.0) as u64), &u, ext).header("Referer", REFERER).audio_only(&codecs);
        f.abr = jnum(a, &["bandwidth"]).map(|b| b / 1000.0);
        f.tbr = f.abr;
        out.push(f);
    }
    // Old videos without DASH: one FLV/MP4 file.
    if out.is_empty() {
        if let [one] = data["durl"].as_array().map(Vec::as_slice).unwrap_or(&[]) {
            if let Some(u) = jstr(one, &["url"]) {
                let ext = if u.contains(".flv") { "flv" } else { "mp4" };
                let mut f = Format::http("durl", &u, ext).header("Referer", REFERER);
                f.filesize = jnum(one, &["size"]).map(|x| x as u64);
                out.push(f);
            }
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    // A short link: where it leads, unless that is a video page (read below).
    if host(url) == "b23.tv" {
        let (to, _, _) = http.probe(url, &[("Referer", REFERER)]).await?;
        match page(&to) {
            Some(Page::Video) | None => {}
            Some(_) => return Ok(Extracted::Url { url: to }),
        }
    }
    match page(url) {
        Some(Page::Video) | None => {}
        Some(other) => return extract_other(http, url, other).await,
    }
    let (page_url, html) = http.get_text(url, &[("Referer", REFERER)]).await?;
    if !matches!(host(&page_url).as_str(), "bilibili.com") {
        return Err(ExtractError::unsupported(url));
    }
    let state = json_after(&html, "window.__INITIAL_STATE__=").or_else(|| json_after(&html, "__INITIAL_STATE__"));
    if let Some(s) = &state {
        match s["error"]["trueCode"].as_i64() {
            Some(-403) => return Err(ExtractError::login("Bilibili shows this video only to signed-in viewers (--cookies)")),
            Some(-404) => return Err(ExtractError::unavailable("Bilibili: this video was deleted, or is not shown in your region")),
            _ => {}
        }
    }
    let vd = state.as_ref().map(|s| s["videoData"].clone()).unwrap_or(Value::Null);
    // An episode published as a video page leads to its anime page.
    if let Some(r) = jstr(&vd, &["redirect_url"]).filter(|r| r.contains("/bangumi/play/")) {
        return Ok(Extracted::Url { url: r });
    }
    let bvid = jstr(&vd, &["bvid"]).or_else(|| path_parts(&page_url).get(1).cloned()).unwrap_or_default();
    let pages: Vec<Value> = vd["pages"].as_array().cloned().unwrap_or_default();
    let part = query_param(&page_url, "p").and_then(|p| p.parse::<usize>().ok());

    // A video of several parts, linked without `?p=`: a playlist of its parts.
    if pages.len() > 1 && part.is_none() {
        return Ok(Extracted::Playlist(Playlist {
            id: bvid.clone(),
            title: jstr(&vd, &["title"]).unwrap_or_else(|| bvid.clone()),
            extractor: "bilibili".into(),
            webpage_url: format!("https://www.bilibili.com/video/{bvid}"),
            uploader: jstr(&vd, &["owner", "name"]),
            entries: pages
                .iter()
                .enumerate()
                .map(|(i, p)| Entry {
                    url: format!("https://www.bilibili.com/video/{bvid}?p={}", i + 1),
                    id: Some(format!("{bvid}_p{}", i + 1)),
                    title: jstr(p, &["part"]),
                    duration: jnum(p, &["duration"]),
                    uploader: None,
                })
                .collect(),
        }));
    }
    let page = part.and_then(|p| pages.get(p.saturating_sub(1)).cloned());
    let in_page = json_after(&html, "window.__playinfo__=").or_else(|| json_after(&html, "__playinfo__"));
    let data = match (&page, in_page) {
        (None, Some(pi)) if pi["data"].is_object() => pi["data"].clone(),
        _ => {
            let cid = page.as_ref().and_then(|p| jstr(p, &["cid"])).or_else(|| jstr(&vd, &["cid"]))
                .ok_or_else(|| ExtractError::parse("Bilibili page without video data"))?;
            let api = format!("https://api.bilibili.com/x/player/playurl?bvid={bvid}&cid={cid}&fnval=4048&fourk=1&qn=127");
            let r = http.get_json(&api, &[("Referer", REFERER)]).await?;
            if r["code"].as_i64().unwrap_or(0) != 0 {
                return Err(ExtractError::unavailable(format!("Bilibili: {}", jstr(&r, &["message"]).unwrap_or_default())));
            }
            r["data"].clone()
        }
    };
    let formats = dash_formats(&data);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Bilibili returned no streams (region-locked, paid, or needs --cookies)"));
    }
    let ts = jnum(&vd, &["pubdate"]).map(|t| t as i64);
    let mut title = jstr(&vd, &["title"]).unwrap_or_else(|| bvid.clone());
    if let (Some(p), Some(n)) = (&page, part) {
        if pages.len() > 1 {
            title = format!("{title} p{n:02} {}", jstr(p, &["part"]).unwrap_or_default());
        }
    }
    Ok(Extracted::Video(Media {
        id: match part {
            Some(n) if pages.len() > 1 => format!("{bvid}_p{n}"),
            _ => bvid.clone(),
        },
        title,
        extractor: "bilibili".into(),
        webpage_url: page_url,
        uploader: jstr(&vd, &["owner", "name"]),
        uploader_id: jstr(&vd, &["owner", "mid"]),
        duration: page.as_ref().and_then(|p| jnum(p, &["duration"])).or_else(|| jnum(&vd, &["duration"])).or_else(|| jnum(&data, &["timelength"]).map(|ms| ms / 1000.0)),
        description: jstr(&vd, &["desc"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        view_count: jnum(&vd, &["stat", "view"]).map(|x| x as u64),
        like_count: jnum(&vd, &["stat", "like"]).map(|x| x as u64),
        thumbnail: jstr(&vd, &["pic"]).map(|u| crate::extract::util::abs_url(&u)),
        formats,
        http_headers: [("Referer".to_string(), REFERER.to_string())].into(),
        ..Default::default()
    }))
}

/// A Bilibili JSON API answer; a 412 is its risk control turning the request away.
async fn api(http: &Http, url: &str, referer: &str) -> Result<Value> {
    http.get_json(url, &[("Referer", referer), ("Origin", "https://www.bilibili.com")]).await.map_err(|e| {
        if e.message.contains("412") {
            ExtractError::blocked("bilibili.com")
        } else {
            e
        }
    })
}

/// The `data` (or `result`) of an answer with `code` 0, else the error it stands for.
fn api_data(r: &Value, key: &str) -> Result<Value> {
    match r["code"].as_i64().unwrap_or(0) {
        0 => Ok(r[key].clone()),
        -101 => Err(ExtractError::login("Bilibili: this needs a signed-in session (--cookies)")),
        -403 => Err(ExtractError::login("Bilibili: this is private to its owner (--cookies of that account)")),
        -404 | 62002 | 62004 => Err(ExtractError::unavailable("Bilibili: not found (deleted, or not shown in your region)")),
        -352 | -401 | -412 => Err(ExtractError::blocked("bilibili.com")),
        c => Err(ExtractError::unavailable(format!("Bilibili: {}", jstr(r, &["message"]).unwrap_or_else(|| format!("error {c}"))))),
    }
}

const MIXIN: [usize; 64] = [
    46, 47, 18, 2, 53, 8, 23, 32, 15, 50, 10, 31, 58, 3, 45, 35, 27, 43, 5, 49, 33, 9, 42, 19, 29, 28, 14, 39, 12, 38, 41, 13, 37, 48,
    7, 16, 24, 55, 40, 61, 26, 17, 0, 1, 60, 51, 30, 4, 22, 25, 54, 21, 56, 59, 6, 63, 57, 62, 11, 36, 20, 34, 44, 52,
];

/// The web app's request-signing key (`wbi`): its two key file names, shuffled by the app's table.
fn wbi_key(img_url: &str, sub_url: &str) -> String {
    let stem = |u: &str| u.rsplit('/').next().unwrap_or(u).split('.').next().unwrap_or("").to_string();
    let lookup: Vec<char> = format!("{}{}", stem(img_url), stem(sub_url)).chars().collect();
    MIXIN.iter().filter_map(|&i| lookup.get(i)).take(32).collect()
}

/// `params` signed as the web app signs them: sorted, `wts` added, and `w_rid` = md5(query + key).
fn wbi_sign(params: &[(&str, String)], key: &str, wts: i64) -> String {
    use md5::{Digest, Md5};
    let mut p: Vec<(String, String)> = params.iter().map(|(k, v)| (k.to_string(), v.chars().filter(|c| !"!'()*".contains(*c)).collect())).collect();
    p.push(("wts".into(), wts.to_string()));
    p.sort();
    let q = url::form_urlencoded::Serializer::new(String::new()).extend_pairs(&p).finish();
    let rid: String = Md5::digest(format!("{q}{key}").as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
    format!("{q}&w_rid={rid}")
}

async fn signed_query(http: &Http, params: &[(&str, String)]) -> Result<String> {
    let nav = api(http, "https://api.bilibili.com/x/web-interface/nav", REFERER).await?;
    let img = &nav["data"]["wbi_img"];
    let (Some(a), Some(b)) = (jstr(img, &["img_url"]), jstr(img, &["sub_url"])) else {
        return Err(ExtractError::parse("Bilibili gave no signing key"));
    };
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    Ok(wbi_sign(params, &wbi_key(&a, &b), now))
}

fn video_entry(bvid: &str, title: Option<String>, duration: Option<f64>) -> Entry {
    Entry { url: format!("https://www.bilibili.com/video/{bvid}"), id: Some(bvid.to_string()), title, duration, uploader: None }
}

/// The videos listed under `key` (each with a `bvid`, or `bv_id`).
fn bvid_entries(list: &Value) -> Vec<Entry> {
    list.as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| {
            let b = jstr(v, &["bvid"]).or_else(|| jstr(v, &["bv_id"]))?;
            Some(video_entry(&b, jstr(v, &["title"]), jnum(v, &["duration"])))
        })
        .collect()
}

fn list_of(id: String, title: Option<String>, extractor: &str, url: &str, uploader: Option<String>, entries: Vec<Entry>) -> Extracted {
    Extracted::Playlist(Playlist { title: title.filter(|t| !t.is_empty()).unwrap_or_else(|| id.clone()), id, extractor: extractor.into(), webpage_url: url.to_string(), uploader, entries })
}

/// At most this many pages of any list.
const MAX_PAGES: usize = 200;

async fn extract_other(http: &Http, url: &str, kind: Page) -> Result<Extracted> {
    match kind {
        Page::Video => Err(ExtractError::unsupported(url)),
        Page::Festival(bvid) => Ok(Extracted::Url { url: format!("https://www.bilibili.com/video/{bvid}") }),
        Page::Player(id) => Ok(Extracted::Url { url: format!("https://www.bilibili.com/video/{id}/") }),
        Page::Bangumi(ep) => bangumi_episode(http, url, &ep).await,
        Page::BangumiSeason(ss) => bangumi_season(http, url, &ss, None).await,
        Page::BangumiMedia(md) => {
            let r = api(http, &format!("https://api.bilibili.com/pgc/review/user?media_id={md}"), REFERER).await?;
            let media = api_data(&r, "result")?["media"].clone();
            let ss = jstr(&media, &["season_id"]).ok_or_else(|| ExtractError::unavailable("Bilibili: this show has no season"))?;
            let mut list = bangumi_season(http, url, &ss, jstr(&media, &["title"])).await?;
            if let Extracted::Playlist(p) = &mut list {
                p.id = md;
            }
            Ok(list)
        }
        Page::Cheese(ep) => {
            let r = api(http, &format!("https://api.bilibili.com/pugv/view/web/season?ep_id={ep}"), REFERER).await?;
            Ok(Extracted::Video(cheese_episode(http, &api_data(&r, "data")?, &ep).await?))
        }
        Page::CheeseSeason(ss) => {
            let r = api(http, &format!("https://api.bilibili.com/pugv/view/web/season?season_id={ss}"), REFERER).await?;
            let d = api_data(&r, "data")?;
            let entries = d["episodes"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|e| e["episode_can_view"].as_bool() != Some(false))
                .filter_map(|e| {
                    let id = jstr(e, &["id"])?;
                    Some(Entry {
                        url: format!("https://www.bilibili.com/cheese/play/ep{id}"),
                        id: Some(id),
                        title: jstr(e, &["title"]),
                        duration: jnum(e, &["duration"]),
                        uploader: None,
                    })
                })
                .collect();
            Ok(list_of(ss, jstr(&d, &["title"]), "BilibiliCheeseSeason", url, jstr(&d, &["up_info", "uname"]), entries))
        }
        Page::SpaceVideo(mid) => {
            let referer = format!("https://space.bilibili.com/{mid}/video");
            let order = query_param(url, "order").unwrap_or_else(|| "pubdate".into());
            let mut entries = Vec::new();
            for pn in 1..=MAX_PAGES {
                let params = [
                    ("keyword", String::new()),
                    ("mid", mid.clone()),
                    ("order", order.clone()),
                    ("order_avoided", "true".into()),
                    ("platform", "web".into()),
                    ("pn", pn.to_string()),
                    ("ps", "30".into()),
                    ("tid", "0".into()),
                    ("web_location", "333.1387".into()),
                    ("special_type", String::new()),
                    ("index", "0".into()),
                ];
                let q = signed_query(http, &params).await?;
                let r = api(http, &format!("https://api.bilibili.com/x/space/wbi/arc/search?{q}"), &referer).await?;
                let d = api_data(&r, "data")?;
                let list = d["list"]["vlist"].as_array().cloned().unwrap_or_default();
                for v in &list {
                    // A hidden collection shows as one item: its own list.
                    if v["meta"]["attribute"].as_i64() == Some(156) {
                        if let (Some(m), Some(id)) = (jstr(v, &["mid"]), jstr(v, &["meta", "id"])) {
                            entries.push(Entry { url: format!("https://space.bilibili.com/{m}/lists/{id}?type=season"), id: Some(format!("{m}_{id}")), ..Default::default() });
                        }
                    } else if let Some(b) = jstr(v, &["bvid"]) {
                        entries.push(video_entry(&b, jstr(v, &["title"]), jstr(v, &["length"]).and_then(|l| crate::extract::util::parse_duration(&l))));
                    }
                }
                let total = jnum(&d, &["page", "count"]).unwrap_or(0.0) as usize;
                if list.is_empty() || entries.len() >= total {
                    break;
                }
            }
            Ok(list_of(mid, None, "BilibiliSpaceVideo", url, None, entries))
        }
        Page::SpaceAudio(mid) => {
            let mut entries = Vec::new();
            for pn in 1..=MAX_PAGES {
                let r = api(http, &format!("https://api.bilibili.com/audio/music-service/web/song/upper?uid={mid}&pn={pn}&ps=30&order=1&jsonp=jsonp"), REFERER).await?;
                let d = api_data(&r, "data")?;
                for s in d["data"].as_array().into_iter().flatten() {
                    let Some(id) = jstr(s, &["id"]) else { continue };
                    entries.push(Entry { url: format!("https://www.bilibili.com/audio/au{id}"), id: Some(id), title: jstr(s, &["title"]), duration: jnum(s, &["duration"]), uploader: jstr(s, &["uname"]) });
                }
                if pn as f64 >= jnum(&d, &["pageCount"]).unwrap_or(0.0) {
                    break;
                }
            }
            Ok(list_of(mid, None, "BilibiliSpaceAudio", url, None, entries))
        }
        Page::Collection(mid, sid) => {
            let mut entries = Vec::new();
            let mut meta = Value::Null;
            for pn in 1..=MAX_PAGES {
                let r = api(http, &format!("https://api.bilibili.com/x/polymer/web-space/seasons_archives_list?mid={mid}&season_id={sid}&page_num={pn}&page_size=30"), url).await?;
                let d = api_data(&r, "data")?;
                if meta.is_null() {
                    meta = d["meta"].clone();
                }
                let got = bvid_entries(&d["archives"]);
                let done = got.is_empty();
                entries.extend(got);
                if done || entries.len() as f64 >= jnum(&d, &["page", "total"]).unwrap_or(0.0) {
                    break;
                }
            }
            Ok(list_of(format!("{mid}_{sid}"), jstr(&meta, &["name"]), "BilibiliCollectionList", url, None, entries))
        }
        Page::Series(mid, sid) => {
            let meta = api(http, &format!("https://api.bilibili.com/x/series/series?series_id={sid}"), url).await.map(|r| r["data"]["meta"].clone()).unwrap_or(Value::Null);
            let mut entries = Vec::new();
            for pn in 1..=MAX_PAGES {
                let r = api(http, &format!("https://api.bilibili.com/x/series/archives?mid={mid}&series_id={sid}&pn={pn}&ps=30"), url).await?;
                let d = api_data(&r, "data")?;
                let got = bvid_entries(&d["archives"]);
                let done = got.is_empty();
                entries.extend(got);
                if done || entries.len() as f64 >= jnum(&d, &["page", "total"]).unwrap_or(0.0) {
                    break;
                }
            }
            Ok(list_of(format!("{mid}_{sid}"), jstr(&meta, &["name"]), "BilibiliSeriesList", url, None, entries))
        }
        Page::Favorites(fid) => {
            let r = api(http, &format!("https://api.bilibili.com/x/v3/fav/resource/list?media_id={fid}&pn=1&ps=20"), REFERER).await?;
            let info = api_data(&r, "data")?["info"].clone();
            let ids = api(http, &format!("https://api.bilibili.com/x/v3/fav/resource/ids?media_id={fid}"), REFERER).await?;
            let entries = bvid_entries(&api_data(&ids, "data")?);
            Ok(list_of(fid, jstr(&info, &["title"]), "BilibiliFavoritesList", url, jstr(&info, &["upper", "name"]), entries))
        }
        Page::Watchlater => {
            let r = api(http, "https://api.bilibili.com/x/v2/history/toview/web?jsonp=jsonp", REFERER).await?;
            if r["code"].as_i64() == Some(-101) {
                return Err(ExtractError::login("Bilibili: the watch-later list needs a signed-in session (--cookies)"));
            }
            let entries = bvid_entries(&api_data(&r, "data")?["list"]);
            Ok(list_of("watchlater".into(), Some("稍后再看".into()), "BilibiliWatchlater", url, None, entries))
        }
        Page::Medialist(id) => medialist(http, url, &id).await,
        Page::Category(cat, sub) => {
            let rid = match (cat.as_str(), sub.as_str()) {
                ("kichiku", "mad") => 26,
                ("kichiku", "manual_vocaloid") => 126,
                ("kichiku", "guide") => 22,
                ("kichiku", "theatre") => 216,
                ("kichiku", "course") => 127,
                _ => return Err(ExtractError::unsupported(&format!("{url} (dx reads only the kichiku categories)"))),
            };
            let mut entries = Vec::new();
            for pn in 1..=MAX_PAGES {
                let r = api(http, &format!("https://api.bilibili.com/x/web-interface/newlist?rid={rid}&type=1&ps=20&jsonp=jsonp&pn={pn}"), REFERER).await?;
                let d = api_data(&r, "data")?;
                let got = bvid_entries(&d["archives"]);
                let done = got.is_empty();
                entries.extend(got);
                if done || entries.len() as f64 >= jnum(&d, &["page", "count"]).unwrap_or(0.0) {
                    break;
                }
            }
            let name = format!("{cat}: {sub}");
            Ok(list_of(name.clone(), Some(name), "BilibiliCategory", url, None, entries))
        }
        Page::Audio(id) => {
            let base = "https://www.bilibili.com/audio/music-service-c/web";
            let play = api_data(&api(http, &format!("{base}/url?sid={id}"), url).await?, "data")?;
            let link = play["cdns"].get(0).and_then(Value::as_str).ok_or_else(|| ExtractError::unavailable("Bilibili gave no file for this track"))?;
            let song = api_data(&api(http, &format!("{base}/song/info?sid={id}"), url).await?, "data")?;
            let ext = crate::extract::util::url_ext(link).unwrap_or_else(|| "m4a".into());
            let mut f = Format::http("audio", link, &ext).header("Referer", url).audio_only(if ext == "flac" { "flac" } else { "aac" });
            f.filesize = jnum(&play, &["size"]).map(|x| x as u64);
            let ts = jnum(&song, &["passtime"]).map(|t| t as i64);
            let mut subtitles = std::collections::BTreeMap::new();
            if let Some(l) = jstr(&song, &["lyric"]).filter(|l| l.starts_with("http")) {
                subtitles.insert("origin".to_string(), vec![crate::extract::Subtitle { url: l, ext: "lrc".into(), name: None }]);
            }
            Ok(Extracted::Video(Media {
                id: id.clone(),
                title: jstr(&song, &["title"]).unwrap_or(id),
                extractor: "BilibiliAudio".into(),
                webpage_url: url.to_string(),
                uploader: jstr(&song, &["uname"]),
                description: jstr(&song, &["intro"]),
                duration: jnum(&song, &["duration"]),
                timestamp: ts,
                upload_date: ts.map(date_from_unix),
                view_count: jnum(&song, &["statistic", "play"]).map(|x| x as u64),
                thumbnail: jstr(&song, &["cover"]),
                formats: vec![f],
                subtitles,
                http_headers: [("Referer".to_string(), url.to_string())].into(),
                ..Default::default()
            }))
        }
        Page::AudioAlbum(id) => {
            let base = "https://www.bilibili.com/audio/music-service-c/web";
            let songs = api_data(&api(http, &format!("{base}/song/of-menu?sid={id}&pn=1&ps=100"), url).await?, "data")?;
            let entries: Vec<Entry> = songs["data"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|s| {
                    let sid = jstr(s, &["id"])?;
                    Some(Entry { url: format!("https://www.bilibili.com/audio/au{sid}"), id: Some(sid), title: jstr(s, &["title"]), duration: jnum(s, &["duration"]), uploader: jstr(s, &["uname"]) })
                })
                .collect();
            let menu = api(http, &format!("{base}/menu/info?sid={id}"), url).await.ok().map(|r| r["data"].clone()).unwrap_or(Value::Null);
            Ok(list_of(id, jstr(&menu, &["title"]), "BilibiliAudioAlbum", url, jstr(&menu, &["uname"]), entries))
        }
        Page::Dynamic(id) => {
            let r = api(http, &format!("https://api.bilibili.com/x/polymer/web-dynamic/v1/detail?id={id}"), REFERER).await?;
            let d = api_data(&r, "data")?;
            let link = dynamic_link(&d["item"]).ok_or_else(|| ExtractError::unavailable("Bilibili: this post shares no video"))?;
            Ok(Extracted::Url { url: link })
        }
    }
}

/// The video a post (or the post it forwards) shares.
fn dynamic_link(item: &Value) -> Option<String> {
    for it in [item, &item["orig"]] {
        let md = &it["modules"]["module_dynamic"];
        for path in [["major", "archive"], ["major", "pgc"], ["additional", "reserve"], ["additional", "common"]] {
            if let Some(u) = jstr(&md[path[0]][path[1]], &["jump_url"]).filter(|u| !u.is_empty()) {
                return Some(crate::extract::util::abs_url(&u));
            }
        }
    }
    None
}

async fn bangumi_episode(http: &Http, url: &str, ep: &str) -> Result<Extracted> {
    let page = format!("https://www.bilibili.com/bangumi/play/ep{ep}");
    let r = api(http, &format!("https://api.bilibili.com/pgc/player/web/v2/playurl?fnval=12240&ep_id={ep}"), &page).await?;
    let code = r["code"].as_i64().unwrap_or(0);
    let mut res = if r["result"].is_object() { r["result"].clone() } else { r["data"]["result"].clone() };
    if res.is_null() {
        res = r["data"].clone();
    }
    let blocked = res["plugins"].as_array().into_iter().flatten().any(|p| jstr(p, &["name"]).as_deref() == Some("AreaLimitPanel") && p["config"]["is_block"].as_bool() == Some(true));
    let vi = &res["video_info"];
    if vi["is_drm"].as_bool() == Some(true) {
        return Err(ExtractError::drm("Bilibili"));
    }
    let preview = jstr(&res, &["play_check", "play_detail"]).as_deref() == Some("PLAY_PREVIEW")
        || jstr(&res, &["play_video_type"]).as_deref() == Some("preview")
        || vi["is_preview"].as_i64() == Some(1);
    let formats = dash_formats(vi);
    if blocked || (code != 0 && jstr(&r, &["message"]).is_some_and(|m| m.contains("地区"))) {
        return Err(ExtractError::new("GEO_BLOCKED", "Bilibili: this episode is not available in your region (try --proxy)"));
    }
    // A paid or members-only episode: only a short preview without the right account.
    if code == -10403 || preview || (formats.is_empty() && code != 0) {
        return Err(ExtractError::login("Bilibili: this episode is for paying or premium members only (--cookies of such an account)"));
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Bilibili returned no streams for this episode"));
    }
    let info = api(http, &format!("https://api.bilibili.com/pgc/view/web/season?ep_id={ep}"), &page).await.ok().map(|v| v["result"].clone()).unwrap_or(Value::Null);
    let all: Vec<&Value> = info["episodes"]
        .as_array()
        .into_iter()
        .flatten()
        .chain(info["section"].as_array().into_iter().flatten().flat_map(|s| s["episodes"].as_array().into_iter().flatten()))
        .collect();
    let e = all.iter().find(|e| jstr(e, &["id"]).as_deref() == Some(ep)).copied().cloned().unwrap_or(Value::Null);
    let title = [jstr(&e, &["title"]), jstr(&e, &["long_title"])].into_iter().flatten().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ");
    // As yt-dlp: the episode's number and name (the show is `playlist`/`series` there).
    let title = if title.is_empty() { jstr(&info, &["title"]).unwrap_or_else(|| format!("ep{ep}")) } else { title };
    let ts = jnum(&e, &["pub_time"]).map(|t| t as i64);
    Ok(Extracted::Video(Media {
        id: ep.to_string(),
        title,
        extractor: "BiliBiliBangumi".into(),
        webpage_url: page.clone(),
        duration: jnum(vi, &["timelength"]).map(|ms| ms / 1000.0).or_else(|| jnum(&e, &["duration"]).map(|ms| ms / 1000.0)),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnail: jstr(&e, &["cover"]).or_else(|| jstr(&info, &["square_cover"])),
        description: jstr(&info, &["evaluate"]),
        formats,
        http_headers: [("Referer".to_string(), if url.contains("bilibili.com") { url.to_string() } else { page })].into(),
        ..Default::default()
    }))
}

async fn bangumi_season(http: &Http, url: &str, ss: &str, title: Option<String>) -> Result<Extracted> {
    let r = api(http, &format!("https://api.bilibili.com/pgc/web/season/section?season_id={ss}"), url).await?;
    let d = api_data(&r, "result")?;
    let entries: Vec<Entry> = d["main_section"]["episodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| {
            let id = jstr(e, &["id"])?;
            let u = jstr(e, &["share_url"]).filter(|u| u.starts_with("http")).unwrap_or_else(|| format!("https://www.bilibili.com/bangumi/play/ep{id}"));
            let t = [jstr(e, &["title"]), jstr(e, &["long_title"])].into_iter().flatten().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ");
            Some(Entry { url: u, id: Some(id), title: Some(t).filter(|t| !t.is_empty()), duration: None, uploader: None })
        })
        .collect();
    let title = match title {
        Some(t) => Some(t),
        None => api(http, &format!("https://api.bilibili.com/pgc/view/web/season?season_id={ss}"), url).await.ok().and_then(|v| jstr(&v, &["result", "title"])),
    };
    Ok(list_of(ss.to_string(), title, "BiliBiliBangumiSeason", url, None, entries))
}

async fn cheese_episode(http: &Http, season: &Value, ep: &str) -> Result<Media> {
    let e = season["episodes"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|e| jstr(e, &["id"]).as_deref() == Some(ep))
        .cloned()
        .ok_or_else(|| ExtractError::unavailable("Bilibili: no such course episode"))?;
    if e["ep_status"].as_i64() == Some(-1) {
        return Err(ExtractError::unavailable("Bilibili: this course episode is not out yet"));
    }
    if e["playable"].as_bool() != Some(true) {
        return Err(ExtractError::login("Bilibili: this course episode is for buyers of the course (--cookies of such an account)"));
    }
    let (aid, cid) = (jstr(&e, &["aid"]).unwrap_or_default(), jstr(&e, &["cid"]).unwrap_or_default());
    let r = api(http, &format!("https://api.bilibili.com/pugv/player/web/playurl?avid={aid}&cid={cid}&ep_id={ep}&fnval=16&fourk=1"), REFERER).await?;
    let d = api_data(&r, "data")?;
    if d["is_drm"].as_bool() == Some(true) {
        return Err(ExtractError::drm("Bilibili"));
    }
    let formats = dash_formats(&d);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Bilibili returned no streams for this course episode"));
    }
    let ts = jnum(&e, &["release_date"]).map(|t| t as i64);
    let title = [jstr(&e, &["index"]), jstr(&e, &["title"])].into_iter().flatten().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" - ");
    Ok(Media {
        id: ep.to_string(),
        title: if title.is_empty() { format!("ep{ep}") } else { title },
        extractor: "BilibiliCheese".into(),
        webpage_url: format!("https://www.bilibili.com/cheese/play/ep{ep}"),
        uploader: jstr(season, &["up_info", "uname"]),
        uploader_id: jstr(season, &["up_info", "mid"]),
        duration: jnum(&e, &["duration"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        view_count: jnum(&e, &["play"]).map(|x| x as u64),
        thumbnail: jstr(&e, &["cover"]),
        formats,
        http_headers: [("Referer".to_string(), REFERER.to_string())].into(),
        ..Default::default()
    })
}

async fn medialist(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let (_, html, set) = http.get_with_cookies(url, &[("Referer", REFERER)]).await?;
    // The list API answers only a visitor who has the cookies (`buvid3`, ...) the page set, as a browser would.
    let cookie = http.cookie_header("https://api.bilibili.com/").into_iter().chain(set).collect::<Vec<_>>().join("; ");
    let state = json_after(&html, "window.__INITIAL_STATE__=").or_else(|| json_after(&html, "__INITIAL_STATE__")).ok_or_else(|| ExtractError::parse("Bilibili: list page without its data"))?;
    for key in ["error", "listError"] {
        let e = &state[key];
        let code = e["code"].as_i64().unwrap_or(200);
        if e.is_object() && code != 200 && code != 0 {
            return Err(match e["trueCode"].as_i64() {
                Some(-400) if id == "watchlater" => ExtractError::login("Bilibili: the watch-later list needs a signed-in session (--cookies)"),
                Some(-403) => ExtractError::login("Bilibili: this list is private to its owner (--cookies of that account)"),
                Some(11010) => ExtractError::unavailable("Bilibili: this list is no longer available"),
                c => ExtractError::unavailable(format!("Bilibili: can't open this list ({} {})", c.unwrap_or(code), jstr(e, &["message"]).unwrap_or_default())),
            });
        }
    }
    let kind = jnum(&state, &["playlist", "type"]).map(|x| x as i64).ok_or_else(|| ExtractError::parse("Bilibili: list page without its type"))?;
    let biz = jnum(&state, &["playlist", "id"]).map(|x| x as i64).ok_or_else(|| ExtractError::parse("Bilibili: list page without its id"))?;
    let mut base = format!("https://api.bilibili.com/x/v2/medialist/resource/list?ps=20&with_current=false&type={kind}&biz_id={biz}");
    if let Some(t) = jnum(&state, &["tid"]) {
        base += &format!("&tid={}", t as i64);
    }
    if let Some(s) = jnum(&state, &["sortFiled"]) {
        base += &format!("&sort_field={}", s as i64);
    }
    if let Some(d) = state["desc"].as_bool() {
        base += &format!("&desc={d}");
    }
    let mut entries = Vec::new();
    let mut oid: Option<String> = None;
    for _ in 0..MAX_PAGES {
        let u = match &oid {
            Some(o) => format!("{base}&oid={o}"),
            None => base.clone(),
        };
        let r = http.get_json(&u, &[("Referer", url), ("Cookie", cookie.as_str())]).await.map_err(|e| {
            if e.message.contains("412") || e.code == "EXTRACT_FAILED" {
                ExtractError::blocked("bilibili.com")
            } else {
                e
            }
        })?;
        let d = api_data(&r, "data")?;
        entries.extend(bvid_entries(&d["media_list"]));
        let last = d["media_list"].as_array().and_then(|a| a.last()).and_then(|m| jstr(m, &["id"]));
        if d["has_more"].as_bool() != Some(true) || last.is_none() || last == oid {
            break;
        }
        oid = last;
    }
    let info = &state["mediaListInfo"];
    Ok(list_of(format!("{kind}_{biz}"), jstr(info, &["title"]), "BilibiliPlaylist", url, jstr(info, &["upper", "name"]), entries))
}

#[cfg(test)]
mod tests {
    #[test]
    fn pages() {
        use super::{page, Page};
        let s = |x: &str| x.to_string();
        assert_eq!(page("https://www.bilibili.com/festival/2023honkaiimpact3gala?bvid=BV1ay4y1d77f"), Some(Page::Festival(s("BV1ay4y1d77f"))));
        assert_eq!(page("https://www.bilibili.com/festival/bh3-7th?bvid=BV1tr4y1f7p2&"), Some(Page::Festival(s("BV1tr4y1f7p2"))));
        assert_eq!(page("https://www.bilibili.com/bangumi/play/ep21495/"), Some(Page::Bangumi(s("21495"))));
        assert_eq!(page("https://www.bilibili.com/bangumi/media/md24097891"), Some(Page::BangumiMedia(s("24097891"))));
        assert_eq!(page("https://www.bilibili.com/bangumi/play/ss26801"), Some(Page::BangumiSeason(s("26801"))));
        assert_eq!(page("https://www.bilibili.com/cheese/play/ep229832"), Some(Page::Cheese(s("229832"))));
        assert_eq!(page("https://www.bilibili.com/cheese/play/ss5918"), Some(Page::CheeseSeason(s("5918"))));
        assert_eq!(page("https://space.bilibili.com/3985676/video"), Some(Page::SpaceVideo(s("3985676"))));
        assert_eq!(page("https://space.bilibili.com/3985676"), Some(Page::SpaceVideo(s("3985676"))));
        assert_eq!(page("https://space.bilibili.com/313580179/upload/audio"), Some(Page::SpaceAudio(s("313580179"))));
        assert_eq!(page("https://space.bilibili.com/2142762/lists/3662502?type=season"), Some(Page::Collection(s("2142762"), s("3662502"))));
        assert_eq!(page("https://space.bilibili.com/2142762/channel/collectiondetail?sid=57445"), Some(Page::Collection(s("2142762"), s("57445"))));
        assert_eq!(page("https://space.bilibili.com/1958703906/lists/547718?type=series"), Some(Page::Series(s("1958703906"), s("547718"))));
        assert_eq!(page("https://space.bilibili.com/1958703906/channel/seriesdetail?sid=547718&ctype=0"), Some(Page::Series(s("1958703906"), s("547718"))));
        assert_eq!(page("https://space.bilibili.com/84912/favlist?fid=1103407912&ftype=create"), Some(Page::Favorites(s("1103407912"))));
        assert_eq!(page("https://www.bilibili.com/medialist/detail/ml1103407912"), Some(Page::Favorites(s("1103407912"))));
        assert_eq!(page("https://www.bilibili.com/watchlater/#/list"), Some(Page::Watchlater));
        assert_eq!(page("https://www.bilibili.com/list/1958703906?sid=547718"), Some(Page::Medialist(s("1958703906"))));
        assert_eq!(page("https://www.bilibili.com/medialist/play/ml1103407912"), Some(Page::Medialist(s("ml1103407912"))));
        assert_eq!(page("https://www.bilibili.com/list/watchlater"), Some(Page::Medialist(s("watchlater"))));
        assert_eq!(page("https://www.bilibili.com/v/kichiku/mad"), Some(Page::Category(s("kichiku"), s("mad"))));
        assert_eq!(page("https://www.bilibili.com/audio/au1003142"), Some(Page::Audio(s("1003142"))));
        assert_eq!(page("https://www.bilibili.com/audio/am10624"), Some(Page::AudioAlbum(s("10624"))));
        assert_eq!(page("http://player.bilibili.com/player.html?aid=92494333&cid=157926707&page=1"), Some(Page::Player(s("av92494333"))));
        assert_eq!(page("https://t.bilibili.com/998134289197432852"), Some(Page::Dynamic(s("998134289197432852"))));
        assert_eq!(page("https://www.bilibili.com/opus/998134289197432852"), Some(Page::Dynamic(s("998134289197432852"))));
        assert_eq!(page("https://www.bilibili.com/video/BV1ms411Q7vw/?p=4"), Some(Page::Video));
        assert_eq!(page("https://live.bilibili.com/196"), None);
        assert_eq!(page("https://www.bilibili.com/anime"), None);
    }

    #[test]
    fn wbi_signing() {
        // The worked example of the web app's signing (bilibili-API-collect): keys, params and wts give this w_rid.
        let key = super::wbi_key(
            "https://i0.hdslb.com/bfs/wbi/7cd084941338484aae1ad9425b84077c.png",
            "https://i0.hdslb.com/bfs/wbi/4932caff0ff746eab6f01bf08b70ac45.png",
        );
        assert_eq!(key, "ea1db124af3c7062474693fa704f4ff8");
        let q = super::wbi_sign(&[("foo", "114".into()), ("bar", "514".into()), ("zab", "1919810".into())], &key, 1702204169);
        assert_eq!(q, "bar=514&foo=114&wts=1702204169&zab=1919810&w_rid=8f6f2b5b3d485fe1886cec6a0be8c5d4");
    }

    #[test]
    fn posts() {
        let d = serde_json::json!({"modules": {"module_dynamic": {"major": null}},
            "orig": {"modules": {"module_dynamic": {"major": {"archive": {"jump_url": "//www.bilibili.com/video/BV1TAmBYVEJr"}}}}}});
        assert_eq!(super::dynamic_link(&d).as_deref(), Some("https://www.bilibili.com/video/BV1TAmBYVEJr"));
        assert_eq!(super::dynamic_link(&serde_json::json!({})), None);
    }

    #[test]
    fn links() {
        assert!(super::matches("https://www.bilibili.com/video/BV13x41117TL"));
        assert!(super::matches("http://www.bilibili.com/video/av1074402/"));
        assert!(super::matches("https://b23.tv/abc"));
        assert!(!super::matches("https://www.bilibili.com/anime"));
        assert!(super::matches("https://www.bilibili.com/video/av114868162141203"));
    }
}
