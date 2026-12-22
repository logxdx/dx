//! BBC pages, all through the BBC media selector (the HLS ladder, DASH, MP4 files and TTML captions of a version id):
//!
//! - News, Sport, Reel and World Service pages (`bbc.com/news/videos/<id>`, `bbc.co.uk/news/articles/<id>`,
//!   `bbc.com/mundo/...`, ...): the page's Next.js data (or `__INITIAL_DATA__`, `SIMORGH_DATA`) names each clip's
//!   version id; old World Service clips carry their MP4 files there directly. A page with several clips is a
//!   playlist.
//! - Programmes, iPlayer episodes, music clips, Radio and Sounds players (`bbc.co.uk/programmes/<pid>`,
//!   `/iplayer/episode/<pid>`, `/sounds/play/<pid>`, ...): the programme's `playlist.json` lists its versions.
//!   iPlayer programmes play only in the UK (the selector answers `geolocation`, reported as `GEO_BLOCKED`).
//! - Listings: iPlayer series (`/iplayer/episodes/<pid>`, through iPlayer's GraphQL API) and collections
//!   (`/iplayer/group/<pid>`), a programme's clips, episodes or broadcasts pages, and programme articles.

use crate::extract::util::{date_from_unix, host, html_unescape, jnum, jstr, json_after, json_after_re, meta, path_parts, query_param, unix_from_iso, url_join};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle, Thumbnail};
use regex::Regex;
use serde_json::{json, Value};
use std::sync::OnceLock;

/// A BBC programme or version id (`b039g8p7`, `p022h44b`, `w172w4dww1jqt5s`).
const ID: &str = r"(?:[pbml][\da-z]{7}|w[\da-z]{7,14})";

fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).unwrap())
}

/// What a BBC link is.
#[derive(Debug, PartialEq)]
enum Kind {
    /// `bbc.co.uk/programmes/articles/<id>`: the clips an article lists.
    Article(String),
    /// `bbc.co.uk/iplayer/episodes/<pid>`: a series' episodes.
    Episodes(String),
    /// `bbc.co.uk/iplayer/group/<pid>`: a collection.
    Group(String),
    /// `bbc.co.uk/programmes/<pid>/(clips|episodes|broadcasts)`.
    ProgrammeList(String),
    /// One programme, episode or clip by its pid.
    Programme(String),
    /// Any other page (news, sport, reel, World Service...).
    Page,
}

fn is_bbc_host(h: &str) -> bool {
    matches!(
        h,
        "bbc.com"
            | "bbc.co.uk"
            | "bbcnewsd73hkzno2ini43t4gblxvycyac5aw4gnv7t2rccijh7745uqd.onion"
            | "bbcweb3hytmzhn5d532owbu6oqadra5z3ar726vq5kgwwn6aucdccrad.onion"
    )
}

fn kind(url: &str) -> Option<Kind> {
    let h = host(url);
    if !is_bbc_host(&h) || path_parts(url).len() < 2 {
        return None;
    }
    static ARTICLE: OnceLock<Regex> = OnceLock::new();
    static IPL: OnceLock<Regex> = OnceLock::new();
    static PLIST: OnceLock<Regex> = OnceLock::new();
    static PROG: OnceLock<Regex> = OnceLock::new();
    let co = r"^https?://(?:www\.)?bbc\.co\.uk/";
    if let Some(c) = re(&ARTICLE, &format!(r"{co}programmes/articles/([a-zA-Z0-9]+)")).captures(url) {
        return Some(Kind::Article(c[1].to_string()));
    }
    if let Some(c) = re(&IPL, &format!(r"{co}iplayer/(episodes|group)/({ID})")).captures(url) {
        return Some(if &c[1] == "episodes" { Kind::Episodes(c[2].to_string()) } else { Kind::Group(c[2].to_string()) });
    }
    if let Some(c) = re(&PLIST, &format!(r"{co}programmes/({ID})/(?:episodes|broadcasts|clips)\b")).captures(url) {
        return Some(Kind::ProgrammeList(c[1].to_string()));
    }
    let prog = format!(
        r"{co}(?:programmes/|iplayer(?:/[^/]+)?/(?:episode/|playlist/)|music/(?:clips|audiovideo/popular)[/#]|radio/player/|(?:sounds|radio)/play/|events/[^/]+/play/[^/]+/)({ID})(?:[/?#]|$)"
    );
    if let Some(c) = re(&PROG, &prog).captures(url) {
        return Some(Kind::Programme(c[1].to_string()));
    }
    Some(Kind::Page)
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// Every clip model (`mediaMetadata`, `aresMediaMetadata`: a title and `versions[0].versionId`) under `v`, in order.
fn clip_models_in(v: &Value) -> Vec<Value> {
    fn walk(v: &Value, out: &mut Vec<Value>) {
        match v {
            Value::Object(m) => {
                if matches!(m.get("type").and_then(Value::as_str), Some("mediaMetadata" | "aresMediaMetadata")) {
                    if let Some(model) = m.get("model").filter(|x| x["versions"][0]["versionId"].as_str().is_some_and(|s| !s.is_empty())) {
                        if !out.iter().any(|o| o["versions"][0]["versionId"] == model["versions"][0]["versionId"]) {
                            out.push(model.clone());
                        }
                        return;
                    }
                }
                m.values().for_each(|x| walk(x, out));
            }
            Value::Array(a) => a.iter().for_each(|x| walk(x, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(v, &mut out);
    out
}

/// Every clip model in the page's Next.js data, in page order.
fn clip_models(next: &Value) -> Vec<Value> {
    clip_models_in(&next["props"]["pageProps"])
}

/// Old World Service clips (`legacyMedia` blocks) that list their MP4 files: (id, block content).
fn legacy_media(v: &Value) -> Vec<(String, Value)> {
    fn walk(v: &Value, out: &mut Vec<(String, Value)>) {
        match v {
            Value::Object(m) => {
                if m.get("type").and_then(Value::as_str) == Some("legacyMedia") {
                    if let Some(c) = m.get("model").and_then(|x| x.get("content")).filter(|c| c["playlist"].is_array()) {
                        let id = jstr(c, &["id"]).unwrap_or_default();
                        if !out.iter().any(|o| o.0 == id) {
                            out.push((id, c.clone()));
                        }
                        return;
                    }
                }
                m.values().for_each(|x| walk(x, out));
            }
            Value::Array(a) => a.iter().for_each(|x| walk(x, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(v, &mut out);
    out
}

fn legacy_formats(content: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    for p in content["playlist"].as_array().into_iter().flatten() {
        let Some(u) = jstr(p, &["url"]).filter(|u| u.starts_with("http")) else { continue };
        let tbr = jnum(p, &["bitrate"]).or_else(|| jstr(p, &["bitrate"]).and_then(|b| b.parse().ok())).map(|b| b / 1000.0);
        let ext = jstr(p, &["format"]).unwrap_or_else(|| "mp4".into());
        let mut f = Format::http(&format!("{ext}-{}", tbr.unwrap_or(0.0) as u64), &u, &ext);
        f.tbr = tbr;
        out.push(f);
    }
    out
}

/// Formats and captions of the media selector answer `d`; `seen` keeps one connection per rendition.
fn from_selection(d: &Value, formats: &mut Vec<Format>, subs: &mut Vec<Subtitle>, seen: &mut Vec<String>) {
    for m in d["media"].as_array().into_iter().flatten() {
        let kind = jstr(m, &["kind"]).unwrap_or_default();
        let conns: Vec<&Value> = m["connection"].as_array().into_iter().flatten().collect();
        // The https connection of each transfer format, whichever CDN comes first.
        for tf in ["hls", "dash", "plain"] {
            let Some(c) = conns
                .iter()
                .find(|c| jstr(c, &["transferFormat"]).as_deref() == Some(tf) && jstr(c, &["protocol"]).as_deref() == Some("https"))
            else {
                continue;
            };
            let Some(href) = jstr(c, &["href"]) else { continue };
            let key = format!("{kind}/{tf}/{}/{}", jstr(m, &["bitrate"]).unwrap_or_default(), jstr(m, &["height"]).unwrap_or_default());
            if seen.contains(&key) {
                continue;
            }
            seen.push(key);
            match (kind.as_str(), tf) {
                ("captions", _) => subs.push(Subtitle { url: href, ext: "ttml".into(), name: None }),
                ("video" | "audio", "hls") => formats.push(Format::hls("hls", &href)),
                ("video" | "audio", "dash") => formats.push(Format::dash("dash", &href)),
                ("video", "plain") => {
                    let br = jnum(m, &["bitrate"]);
                    let mut f = Format::http(&format!("http-{}", br.unwrap_or(0.0) as u64), &href, "mp4");
                    f.width = jnum(m, &["width"]).map(|w| w as u32);
                    f.height = jnum(m, &["height"]).map(|h| h as u32);
                    f.tbr = br;
                    f.filesize = jnum(m, &["media_file_size"]).map(|s| s as u64);
                    formats.push(f);
                }
                ("audio", "plain") => {
                    let br = jnum(m, &["bitrate"]);
                    let mut f = Format::http(&format!("audio-{}", br.unwrap_or(0.0) as u64), &href, "m4a").audio_only("mp4a");
                    f.abr = br;
                    formats.push(f);
                }
                _ => {}
            }
        }
    }
}

/// The media sets yt-dlp asks: `iptv-all` has the best HLS for programmes; `pc` and `mobile-tablet-main` for clips.
const PROGRAMME_SETS: &[&str] = &["iptv-all", "pc"];
const CLIP_SETS: &[&str] = &["pc", "mobile-tablet-main"];

/// The formats and captions of version `vpid`, from the media selector.
async fn select(http: &Http, vpid: &str, sets: &[&str]) -> Result<(Vec<Format>, Vec<Subtitle>)> {
    let mut formats = Vec::new();
    let mut subs = Vec::new();
    let mut seen = Vec::new();
    let mut refusal = None;
    for set in sets {
        let api = format!("https://open.live.bbc.co.uk/mediaselector/6/select/version/2.0/mediaset/{set}/vpid/{vpid}/format/json");
        let (_, d) = http.get_json_status(&api, &[]).await?;
        if let Some(r) = jstr(&d, &["result"]) {
            refusal = Some(r);
            continue;
        }
        from_selection(&d, &mut formats, &mut subs, &mut seen);
    }
    if formats.is_empty() {
        return Err(match refusal.as_deref() {
            Some("geolocation" | "notukerror") => ExtractError::new("GEO_BLOCKED", "BBC: this programme plays only in the UK"),
            Some(r) => ExtractError::unavailable(format!("BBC: the media selector said {r}")),
            None => ExtractError::unavailable("BBC: no streams for this clip"),
        });
    }
    Ok((formats, subs))
}

fn subtitles_map(subs: Vec<Subtitle>) -> std::collections::BTreeMap<String, Vec<Subtitle>> {
    if subs.is_empty() {
        Default::default()
    } else {
        [("en".to_string(), subs)].into_iter().collect()
    }
}

/// An image link with BBC's `$recipe` / `{recipe}` placeholder filled.
fn image(u: &str) -> String {
    let u = u.replace("$recipe", "raw").replace("{recipe}", "raw").replace("$width", "1024");
    if u.starts_with("//") {
        format!("https:{u}")
    } else {
        u
    }
}

async fn clip(http: &Http, model: &Value, page_url: &str) -> Result<Media> {
    let vid = jstr(model, &["versions", "0", "versionId"]).ok_or_else(|| ExtractError::parse("BBC: clip without a version id"))?;
    let (formats, subs) = select(http, &vid, CLIP_SETS).await?;
    let thumb = jstr(model, &["imageUrl"]).map(|u| url_join(page_url, &image(&u)));
    let ts = jnum(model, &["versions", "0", "availableFrom"]).or_else(|| jnum(model, &["firstPublished"])).map(|ms| (ms / 1000.0) as i64);
    let description = ["long", "medium", "short"].iter().find_map(|k| jstr(model, &["synopses", k]).filter(|s| !s.is_empty()));
    Ok(Media {
        id: vid.clone(),
        title: jstr(model, &["title"]).unwrap_or(vid.clone()),
        extractor: "bbc".into(),
        webpage_url: page_url.to_string(),
        description,
        duration: jnum(model, &["versions", "0", "duration"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), width: None, height: None }).collect(),
        thumbnail: thumb,
        formats,
        subtitles: subtitles_map(subs),
        ..Default::default()
    })
}

/// A programme's versions from `playlist.json`: (title, summary, image, [(vpid, duration, version types)]).
fn playlist_versions(pl: &Value) -> (Option<String>, Option<String>, Option<String>, Vec<(String, Option<f64>, Vec<String>)>) {
    let (mut title, mut summary, mut img) = (None, None, None);
    let mut items = Vec::new();
    for v in pl["allAvailableVersions"].as_array().into_iter().flatten() {
        let smp = &v["smpConfig"];
        title = title.or_else(|| jstr(smp, &["title"]));
        summary = summary.or_else(|| jstr(smp, &["summary"]));
        img = img.or_else(|| jstr(smp, &["holdingImageURL"]));
        let types: Vec<String> = v["types"].as_array().into_iter().flatten().filter_map(|t| t.as_str().map(str::to_string)).collect();
        for it in smp["items"].as_array().into_iter().flatten() {
            if !matches!(jstr(it, &["kind"]).as_deref(), Some("programme" | "radioProgramme")) {
                continue;
            }
            if let Some(vpid) = jstr(it, &["vpid"]) {
                if !items.iter().any(|i: &(String, Option<f64>, Vec<String>)| i.0 == vpid) {
                    items.push((vpid, jnum(it, &["duration"]), types.clone()));
                }
            }
        }
    }
    (title, summary, img, items)
}

/// One programme (episode or clip) by its pid.
async fn programme(http: &Http, pid: &str, url: &str) -> Result<Extracted> {
    let (status, pl) = http.get_json_status(&format!("https://www.bbc.co.uk/programmes/{pid}/playlist.json"), &[]).await.unwrap_or((404, Value::Null));
    let (title, summary, img, versions) = if status == 200 { playlist_versions(&pl) } else { (None, None, None, Vec::new()) };
    if versions.is_empty() {
        // No playable version listed: the page itself may still name one.
        let (page_url, html) = http.get_text(url, &[]).await?;
        static VPID: OnceLock<Regex> = OnceLock::new();
        let Some(c) = re(&VPID, &format!(r#""vpid"\s*:\s*"({ID})""#)).captures(&html) else {
            return Err(ExtractError::unavailable(format!("BBC: programme {pid} is not currently available")));
        };
        let vpid = c[1].to_string();
        let (formats, subs) = select(http, &vpid, PROGRAMME_SETS).await?;
        let thumb = meta(&html, &["og:image"]);
        return Ok(Extracted::Video(Media {
            id: vpid.clone(),
            title: meta(&html, &["og:title"]).unwrap_or(vpid),
            extractor: "bbc.co.uk".into(),
            webpage_url: page_url,
            description: meta(&html, &["og:description", "description"]),
            thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), width: None, height: None }).collect(),
            thumbnail: thumb,
            formats,
            subtitles: subtitles_map(subs),
            ..Default::default()
        }));
    }
    let mut formats = Vec::new();
    let mut subs = Vec::new();
    let mut first_err = None;
    let mut duration = None;
    let mut id = None;
    for (vpid, dur, types) in &versions {
        match select(http, vpid, PROGRAMME_SETS).await {
            Ok((fs, ss)) => {
                // The original version first; audio-described and signed versions below it.
                let alt = types.iter().any(|t| t.contains("AudioDescribed") || t.contains("Signed"));
                for mut f in fs {
                    f.format_note = Some(types.join(", ")).filter(|n| !n.is_empty());
                    if alt {
                        f.preference = Some(-10);
                        f.format_id = format!("{}-{}", f.format_id, types.join("-").to_ascii_lowercase());
                    }
                    formats.push(f);
                }
                if subs.is_empty() {
                    subs = ss;
                }
                id = id.or_else(|| Some(vpid.clone()));
                duration = duration.or(*dur);
            }
            Err(e) => first_err = first_err.or(Some(e)),
        }
    }
    if formats.is_empty() {
        return Err(first_err.unwrap_or_else(|| ExtractError::unavailable("BBC: no streams for this programme")));
    }
    let id = id.unwrap_or_else(|| pid.to_string());
    let thumb = img.map(|u| image(&u));
    Ok(Extracted::Video(Media {
        title: title.unwrap_or_else(|| id.clone()),
        id,
        extractor: "bbc.co.uk".into(),
        webpage_url: url.split('#').next().unwrap_or(url).to_string(),
        description: summary,
        duration,
        thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), width: None, height: None }).collect(),
        thumbnail: thumb,
        formats,
        subtitles: subtitles_map(subs),
        ..Default::default()
    }))
}

fn programme_entry(pid: String, title: Option<String>) -> Entry {
    Entry { url: format!("https://www.bbc.co.uk/programmes/{pid}"), id: Some(pid), title, ..Default::default() }
}

/// `bbc.co.uk/programmes/articles/<id>`: the clips the article lists.
fn article_clips(html: &str) -> Vec<String> {
    static CLIP: OnceLock<Regex> = OnceLock::new();
    static OLD: OnceLock<Regex> = OnceLock::new();
    let mut out: Vec<String> = Vec::new();
    let clip = re(&CLIP, &format!(r#"<div[^>]+class="[^"]*\bprogramme--clip\b[^"]*"[^>]*\bdata-pid="({ID})""#));
    let old = re(&OLD, &format!(r#"<div[^>]+typeof="Clip"[^>]+resource="[^"]*/({ID})""#));
    for c in clip.captures_iter(html).chain(old.captures_iter(html)) {
        if !out.contains(&c[1].to_string()) {
            out.push(c[1].to_string());
        }
    }
    out
}

/// The pids a programme listing page shows (`data-pid`), and its next page.
fn listing_page(html: &str) -> (Vec<String>, Option<String>) {
    static PID: OnceLock<Regex> = OnceLock::new();
    static NEXT: OnceLock<Regex> = OnceLock::new();
    let mut ids: Vec<String> = Vec::new();
    for c in re(&PID, &format!(r#"data-pid=["']({ID})["']"#)).captures_iter(html) {
        if !ids.contains(&c[1].to_string()) {
            ids.push(c[1].to_string());
        }
    }
    let next = re(&NEXT, r#"(?s)<li[^>]+class=["']pagination__next["'][^>]*>\s*<a[^>]+href=["']([^"']+)["']"#).captures(html).map(|c| html_unescape(&c[1]));
    (ids, next)
}

async fn programme_list(http: &Http, pid: &str, url: &str) -> Result<Extracted> {
    let single = query_param(url, "page").is_some();
    let (page_url, mut html) = http.get_text(url, &[]).await?;
    let title = meta(&html, &["og:title"]).unwrap_or_else(|| pid.to_string());
    let mut ids: Vec<String> = Vec::new();
    let mut at = page_url.clone();
    for _ in 0..100 {
        let (found, next) = listing_page(&html);
        for id in found {
            if !ids.contains(&id) && id != pid {
                ids.push(id);
            }
        }
        let Some(next) = next.filter(|_| !single) else { break };
        at = url_join(&at, &next);
        html = http.get_text(&at, &[]).await?.1;
    }
    Ok(Extracted::Playlist(Playlist {
        id: pid.to_string(),
        title,
        extractor: "bbc.co.uk:playlist".into(),
        webpage_url: page_url,
        uploader: None,
        entries: ids.into_iter().map(|id| programme_entry(id, None)).collect(),
    }))
}

fn default_of(v: &Value, key: &str) -> Option<String> {
    jstr(v, &[key, "default"])
}

/// iPlayer's GraphQL query for a series' episodes (the persisted query id its web app sends).
async fn episodes_api(http: &Http, pid: &str, per_page: u32, page: u32, series: Option<&str>) -> Result<Value> {
    let mut vars = json!({"id": pid, "page": page, "perPage": per_page});
    if let Some(s) = series {
        vars["sliceId"] = json!(s);
    }
    let body = json!({"id": "5692d93d5aac8d796a0305e895e61551", "variables": vars});
    let r = http.post_json("https://graph.ibl.api.bbc.co.uk/", &body, &[]).await?;
    r.pointer("/data/programme").filter(|p| p.is_object()).cloned().ok_or_else(|| ExtractError::unavailable(format!("BBC iPlayer: no programme {pid}")))
}

/// The slice id the programme lists for series `series` (itself, or `<pid>-structural-<n>-<series>`).
fn slice_id(programme: &Value, series: &str) -> String {
    programme["slices"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| jstr(s, &["id"]))
        .find(|id| id == series || id.ends_with(&format!("-{series}")))
        .unwrap_or_else(|| series.to_string())
}

fn episode_entries(data: &Value) -> Vec<Entry> {
    data.pointer("/entities/results")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|el| {
            let ep = &el["episode"];
            let id = jstr(ep, &["id"])?;
            Some(Entry {
                url: format!("https://www.bbc.co.uk/iplayer/episode/{id}"),
                id: Some(id),
                title: default_of(ep, "subtitle").or_else(|| default_of(ep, "title")),
                ..Default::default()
            })
        })
        .collect()
}

async fn iplayer_episodes(http: &Http, pid: &str, url: &str) -> Result<Extracted> {
    let mut series = query_param(url, "seriesId");
    let page = query_param(url, "page").and_then(|p| p.parse::<u32>().ok());
    if let Some(s) = series.clone() {
        // iPlayer's slice ids now read `<pid>-structural-<n>-<seriesId>`.
        let d = episodes_api(http, pid, 1, 1, None).await?;
        series = Some(slice_id(&d, &s));
    }
    let mut entries = Vec::new();
    let title;
    if let Some(p) = page {
        let d = episodes_api(http, pid, 36, p, series.as_deref()).await?;
        title = default_of(&d, "title");
        entries = episode_entries(&d);
    } else {
        let first = episodes_api(http, pid, 100, 1, series.as_deref()).await?;
        title = default_of(&first, "title");
        let count = jnum(&first, &["entities", "pagination", "count"]).unwrap_or(0.0) as usize;
        entries.extend(episode_entries(&first));
        let mut p = 2;
        while entries.len() < count && p <= 50 {
            let d = episodes_api(http, pid, 100, p, series.as_deref()).await?;
            let more = episode_entries(&d);
            if more.is_empty() {
                break;
            }
            entries.extend(more);
            p += 1;
        }
    }
    Ok(Extracted::Playlist(Playlist {
        id: pid.to_string(),
        title: title.unwrap_or_else(|| pid.to_string()),
        extractor: "bbc.co.uk:iplayer:episodes".into(),
        webpage_url: url.to_string(),
        uploader: None,
        entries,
    }))
}

async fn group_api(http: &Http, pid: &str, per_page: u32, page: u32) -> Result<Value> {
    let d = http.get_json(&format!("https://ibl.api.bbc.co.uk/ibl/v1/groups/{pid}/episodes?page={page}&per_page={per_page}"), &[]).await?;
    d.get("group_episodes").filter(|g| g.is_object()).cloned().ok_or_else(|| ExtractError::unavailable(format!("BBC iPlayer: no group {pid}")))
}

fn group_entries(data: &Value) -> Vec<Entry> {
    data["elements"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|ep| {
            let id = jstr(ep, &["id"])?;
            Some(Entry {
                url: format!("https://www.bbc.co.uk/iplayer/episode/{id}"),
                id: Some(id),
                title: jstr(ep, &["subtitle"]).or_else(|| jstr(ep, &["title"])),
                ..Default::default()
            })
        })
        .collect()
}

async fn iplayer_group(http: &Http, pid: &str, url: &str) -> Result<Extracted> {
    let page = query_param(url, "page").and_then(|p| p.parse::<u32>().ok());
    let mut entries = Vec::new();
    let first = group_api(http, pid, if page.is_some() { 36 } else { 200 }, page.unwrap_or(1)).await?;
    let title = jstr(&first, &["group", "title"]);
    entries.extend(group_entries(&first));
    if page.is_none() {
        let count = jnum(&first, &["count"]).unwrap_or(0.0) as usize;
        let mut p = 2;
        while entries.len() < count && p <= 50 {
            let more = group_entries(&group_api(http, pid, 200, p).await?);
            if more.is_empty() {
                break;
            }
            entries.extend(more);
            p += 1;
        }
    }
    Ok(Extracted::Playlist(Playlist {
        id: pid.to_string(),
        title: title.unwrap_or_else(|| pid.to_string()),
        extractor: "bbc.co.uk:iplayer:group".into(),
        webpage_url: url.to_string(),
        uploader: None,
        entries,
    }))
}

/// The page's state: Next.js data, else `window.__INITIAL_DATA__` (a JSON string or object), else `SIMORGH_DATA`.
fn page_state(html: &str) -> Value {
    static NEXT: OnceLock<Regex> = OnceLock::new();
    if let Some(n) = json_after_re(html, re(&NEXT, r#"<script[^>]+id="__NEXT_DATA__"[^>]*>"#)) {
        return n;
    }
    if let Some(at) = html.find("__INITIAL_DATA__") {
        let rest = html[at + "__INITIAL_DATA__".len()..].trim_start().trim_start_matches('=').trim_start();
        if rest.starts_with('"') {
            // A JSON string holding the JSON.
            let mut de = serde_json::Deserializer::from_str(rest).into_iter::<String>();
            if let Some(Ok(s)) = de.next() {
                if let Ok(v) = serde_json::from_str::<Value>(&s) {
                    return v;
                }
            }
        } else if let Some(v) = json_after(html, "__INITIAL_DATA__") {
            return v;
        }
    }
    json_after(html, "SIMORGH_DATA").unwrap_or(Value::Null)
}

/// A `media.items` player entry: (vpid, title, duration, image, the item that holds it).
type MediaItem = (String, String, Option<f64>, Option<String>, Value);

/// `media.items` players in `__INITIAL_DATA__` (BBC Three clips, video pages).
fn media_items(v: &Value) -> Vec<MediaItem> {
    fn walk(v: &Value, out: &mut Vec<MediaItem>) {
        match v {
            Value::Object(m) => {
                if let Some(items) = m.get("media").and_then(|x| x.get("items")).and_then(Value::as_array) {
                    for it in items {
                        let (Some(id), Some(t)) = (jstr(it, &["id"]), jstr(it, &["title"])) else { continue };
                        if !out.iter().any(|o| o.0 == id) {
                            out.push((id, t, jnum(it, &["duration"]), jstr(it, &["holdingImageUrl"]), v.clone()));
                        }
                    }
                }
                m.values().for_each(|x| walk(x, out));
            }
            Value::Array(a) => a.iter().for_each(|x| walk(x, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(v, &mut out);
    out
}

/// A version id the page's markup names (older story pages): `data-media-vpid`, `externalIdentifier`, `videoId:`.
fn markup_vpid(html: &str) -> Option<String> {
    static RES: OnceLock<Vec<Regex>> = OnceLock::new();
    let res = RES.get_or_init(|| {
        [
            format!(r#"data-(?:video-player|media)-vpid="({ID})""#),
            format!(r#"<param[^>]+name="externalIdentifier"[^>]+value="({ID})""#),
            format!(r#"videoId\s*:\s*["']({ID})["']"#),
        ]
        .iter()
        .map(|p| Regex::new(p).unwrap())
        .collect()
    });
    res.iter().find_map(|r| r.captures(html).map(|c| c[1].to_string()))
}

fn page_title(html: &str) -> String {
    meta(&html, &["og:title"])
        .or_else(|| crate::extract::util::html_title(html))
        .map(|t| {
            let t = html_unescape(&t);
            match t.rfind(" - BBC") {
                Some(i) if i > 0 => t[..i].trim().to_string(),
                _ => t,
            }
        })
        .unwrap_or_else(|| "BBC".into())
}

/// One media item of an `__INITIAL_DATA__` player.
async fn media_item(http: &Http, it: &MediaItem, page_url: &str) -> Result<Media> {
    let (formats, subs) = select(http, &it.0, CLIP_SETS).await?;
    let parent = &it.4;
    let desc: Vec<String> = parent["summary"]["blocks"].as_array().into_iter().flatten().filter_map(|b| jstr(b, &["model", "text"])).collect();
    let ts = parent["metadata"]["items"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|m| jstr(m, &["label"]).as_deref() == Some("Published"))
        .and_then(|m| jstr(m, &["timestamp"]))
        .and_then(|t| unix_from_iso(&t));
    let thumb = it.3.as_deref().map(image);
    Ok(Media {
        id: it.0.clone(),
        title: it.1.clone(),
        extractor: "bbc".into(),
        webpage_url: page_url.to_string(),
        description: (!desc.is_empty()).then(|| desc.join("\n\n")),
        duration: it.2,
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), width: None, height: None }).collect(),
        thumbnail: thumb,
        formats,
        subtitles: subtitles_map(subs),
        ..Default::default()
    })
}

/// One `legacyMedia` clip (its MP4 files listed in the page).
fn legacy_clip(id: &str, content: &Value, title: &str, page_url: &str) -> Media {
    let thumb = jstr(content, &["image", "href"]);
    Media {
        id: if id.is_empty() { path_parts(page_url).last().cloned().unwrap_or_default() } else { id.to_string() },
        title: title.to_string(),
        extractor: "bbc".into(),
        webpage_url: page_url.to_string(),
        thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), width: None, height: None }).collect(),
        thumbnail: thumb,
        formats: legacy_formats(content),
        ..Default::default()
    }
}

/// Any other BBC page: the clips its data or markup names.
async fn page(http: &Http, url: &str) -> Result<Extracted> {
    let (base, wanted) = match url.split_once("#bbc-vpid=") {
        Some((b, v)) => (b.to_string(), Some(v.to_string())),
        None => (url.to_string(), None),
    };
    let (page_url, html) = http.get_text(&base, &[]).await?;
    let state = page_state(&html);
    let mut models = clip_models(&state);
    if models.is_empty() {
        models = clip_models_in(&state);
    }
    let items = if models.is_empty() { media_items(&state) } else { Vec::new() };
    let legacy = if models.is_empty() && items.is_empty() { legacy_media(&state) } else { Vec::new() };
    let title = page_title(&html);
    let key = |i: usize| -> String {
        if let Some(m) = models.get(i) {
            return jstr(m, &["versions", "0", "versionId"]).unwrap_or_default();
        }
        if let Some(it) = items.get(i) {
            return it.0.clone();
        }
        legacy.get(i).map(|l| l.0.clone()).unwrap_or_default()
    };
    // Only one of the three lists is filled.
    let count = models.len() + items.len() + legacy.len();
    async fn one(http: &Http, i: usize, models: &[Value], items: &[MediaItem], legacy: &[(String, Value)], title: &str, page_url: &str) -> Result<Media> {
        if let Some(m) = models.get(i) {
            return clip(http, m, page_url).await;
        }
        if let Some(it) = items.get(i) {
            return media_item(http, it, page_url).await;
        }
        let (id, c) = &legacy[i];
        Ok(legacy_clip(id, c, title, page_url))
    }
    if let Some(v) = wanted {
        let i = (0..count).find(|&i| key(i) == v).ok_or_else(|| ExtractError::unavailable("BBC: that clip is no longer on the page"))?;
        return Ok(Extracted::Video(one(http, i, &models, &items, &legacy, &title, &page_url).await?));
    }
    match count {
        0 => {}
        1 => return Ok(Extracted::Video(one(http, 0, &models, &items, &legacy, &title, &page_url).await?)),
        _ => {
            let entries = (0..count)
                .map(|i| Entry {
                    url: format!("{page_url}#bbc-vpid={}", key(i)),
                    id: Some(key(i)),
                    title: models.get(i).and_then(|m| jstr(m, &["title"])).or_else(|| items.get(i).map(|it| it.1.clone())),
                    duration: models.get(i).and_then(|m| jnum(m, &["versions", "0", "duration"])).or_else(|| items.get(i).and_then(|it| it.2)),
                    uploader: None,
                })
                .collect();
            return Ok(Extracted::Playlist(Playlist {
                id: path_parts(&page_url).last().cloned().unwrap_or_else(|| "bbc".into()),
                title,
                extractor: "bbc".into(),
                webpage_url: page_url.clone(),
                uploader: Some("BBC".into()),
                entries,
            }));
        }
    }
    // Learning English and similar pages: a programme player (`<div class="video" data-pid=...>`).
    static GROUP: OnceLock<Regex> = OnceLock::new();
    if let Some(c) = re(&GROUP, &format!(r#"<div[^>]+\bclass=["']video["'][^>]+\bdata-pid=["']({ID})"#)).captures(&html) {
        return Ok(Extracted::Url { url: format!("https://www.bbc.co.uk/programmes/{}", &c[1]) });
    }
    if let Some(vpid) = markup_vpid(&html) {
        let (formats, subs) = select(http, &vpid, CLIP_SETS).await?;
        let ts = meta(&html, &["article:published_time"]).and_then(|t| unix_from_iso(&t));
        return Ok(Extracted::Video(Media {
            id: vpid,
            title,
            extractor: "bbc".into(),
            webpage_url: page_url,
            description: meta(&html, &["og:description", "description"]),
            timestamp: ts,
            upload_date: ts.map(date_from_unix),
            formats,
            subtitles: subtitles_map(subs),
            ..Default::default()
        }));
    }
    Err(ExtractError::unavailable("BBC: no video on this page"))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Article(id) => {
            let (page_url, html) = http.get_text(url, &[]).await?;
            Ok(Extracted::Playlist(Playlist {
                id,
                title: meta(&html, &["og:title"]).unwrap_or_else(|| "BBC".into()),
                extractor: "bbc.co.uk:article".into(),
                webpage_url: page_url,
                uploader: None,
                entries: article_clips(&html).into_iter().map(|p| programme_entry(p, None)).collect(),
            }))
        }
        Kind::Episodes(pid) => iplayer_episodes(http, &pid, url).await,
        Kind::Group(pid) => iplayer_group(http, &pid, url).await,
        Kind::ProgrammeList(pid) => programme_list(http, &pid, url).await,
        Kind::Programme(pid) => programme(http, &pid, url).await,
        Kind::Page => page(http, url).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_kinds() {
        let k = |u: &str| kind(u);
        assert_eq!(k("https://www.bbc.com/news/videos/cke898jj03g8o"), Some(Kind::Page));
        assert_eq!(k("https://www.bbc.com/reel/video/p07c6sb6/how-positive-thinking-is-harming-your-happiness"), Some(Kind::Page));
        assert_eq!(k("http://www.bbc.co.uk/programmes/b039g8p7"), Some(Kind::Programme("b039g8p7".into())));
        assert_eq!(k("http://www.bbc.co.uk/iplayer/episode/b00yng5w/The_Man_in_Black"), Some(Kind::Programme("b00yng5w".into())));
        assert_eq!(k("http://www.bbc.co.uk/iplayer/cbeebies/episode/b0480276/bing-14-atchoo"), Some(Kind::Programme("b0480276".into())));
        assert_eq!(k("http://www.bbc.co.uk/music/clips#p02frcc3"), Some(Kind::Programme("p02frcc3".into())));
        assert_eq!(k("https://www.bbc.co.uk/music/audiovideo/popular#p055bc55"), Some(Kind::Programme("p055bc55".into())));
        assert_eq!(k("http://www.bbc.co.uk/programmes/p028bfkf/player"), Some(Kind::Programme("p028bfkf".into())));
        assert_eq!(k("https://www.bbc.co.uk/programmes/w172w4dww1jqt5s"), Some(Kind::Programme("w172w4dww1jqt5s".into())));
        assert_eq!(k("https://www.bbc.co.uk/sounds/play/w3ct5rgx"), Some(Kind::Programme("w3ct5rgx".into())));
        assert_eq!(k("http://www.bbc.co.uk/programmes/b05rcz9v/clips"), Some(Kind::ProgrammeList("b05rcz9v".into())));
        assert_eq!(k("http://www.bbc.co.uk/programmes/b05rcz9v/broadcasts/2016/06"), Some(Kind::ProgrammeList("b05rcz9v".into())));
        assert_eq!(k("https://www.bbc.co.uk/iplayer/episodes/b094m5t9/doctor-foster?seriesId=b094m6nv"), Some(Kind::Episodes("b094m5t9".into())));
        assert_eq!(k("https://www.bbc.co.uk/iplayer/group/p081d7j7?page=2"), Some(Kind::Group("p081d7j7".into())));
        assert_eq!(
            k("http://www.bbc.co.uk/programmes/articles/3jNQLTMrPlYGTBn0WV6M2MS/not-your-typical-role-model"),
            Some(Kind::Article("3jNQLTMrPlYGTBn0WV6M2MS".into()))
        );
        assert_eq!(k("https://www.bbcnewsd73hkzno2ini43t4gblxvycyac5aw4gnv7t2rccijh7745uqd.onion/news/av/world-europe-63208576"), Some(Kind::Page));
        assert_eq!(k("https://www.bbc.co.uk/news"), None);
        assert_eq!(k("https://example.com/news/videos/x"), None);
    }

    #[test]
    fn models_and_selection() {
        let next = serde_json::json!({"props": {"pageProps": {"page": {"x": {"contents": [{"type": "video", "model": {"blocks": [
            {"type": "media", "model": {"blocks": [{"type": "mediaMetadata", "model": {"title": "T", "versions": [{"versionId": "p0pv2swl", "duration": 119}]}}]}}]}}]}}}}});
        let m = clip_models(&next);
        assert_eq!(m.len(), 1);
        assert_eq!(m[0]["title"], "T");
        let ares = serde_json::json!({"pageData": {"content": {"model": {"blocks": [{"type": "video", "model": {"blocks": [{"type": "aresMedia", "model": {"blocks": [
            {"type": "aresMediaMetadata", "model": {"title": "A", "versions": [{"versionId": "p0abcdef"}]}}]}}]}}]}}}});
        assert_eq!(clip_models_in(&ares).len(), 1);
        let sel = serde_json::json!({"media": [
            {"kind": "video", "bitrate": "800", "width": "640", "height": "360", "connection": [
                {"transferFormat": "plain", "protocol": "http", "href": "http://a/x.mp4"},
                {"transferFormat": "plain", "protocol": "https", "href": "https://a/x.mp4"},
                {"transferFormat": "plain", "protocol": "https", "href": "https://b/x.mp4"}]},
            {"kind": "captions", "connection": [{"transferFormat": "plain", "protocol": "https", "href": "https://a/c.xml"}]}]});
        let (mut f, mut s, mut seen) = (Vec::new(), Vec::new(), Vec::new());
        from_selection(&sel, &mut f, &mut s, &mut seen);
        assert_eq!((f.len(), f[0].url.as_str(), f[0].height), (1, "https://a/x.mp4", Some(360)));
        assert_eq!(s[0].ext, "ttml");
    }

    #[test]
    fn legacy_and_initial_data() {
        let st = serde_json::json!({"pageData": {"content": {"model": {"blocks": [{"type": "legacyMedia", "model": {"content": {"id": "39275083",
            "image": {"href": "http://a/i.jpg"}, "playlist": [{"format": "mp4", "bitrate": "168000", "url": "https://w/lo.mp4"},
            {"format": "mp4", "bitrate": "904000", "url": "https://w/hi.mp4"}]}}}]}}}});
        let l = legacy_media(&st);
        assert_eq!(l.len(), 1);
        let f = legacy_formats(&l[0].1);
        assert_eq!((f[1].format_id.as_str(), f[1].tbr), ("mp4-904", Some(904.0)));
        let html = r#"<script>window.__INITIAL_DATA__="{\"data\":{\"x\":{\"name\":\"media-experience\",\"data\":{\"initialItem\":{\"mediaItem\":{\"media\":{\"items\":[{\"id\":\"p06556y5\",\"title\":\"Things\",\"duration\":321}]}}}}}}}";</script>"#;
        let items = media_items(&page_state(html));
        assert_eq!((items.len(), items[0].0.as_str(), items[0].2), (1, "p06556y5", Some(321.0)));
    }

    #[test]
    fn programme_data_and_listings() {
        let pl = serde_json::json!({"allAvailableVersions": [
            {"pid": "m0031zhm", "types": ["Original"], "smpConfig": {"title": "Beechgrove", "summary": "S", "holdingImageURL": "//ichef.bbci.co.uk/images/ic/$recipe/p0p9xbtp.jpg",
             "items": [{"vpid": "m0031zhm", "kind": "programme", "duration": 1740}]}},
            {"pid": "m0031zz1", "types": ["Signed"], "smpConfig": {"items": [{"vpid": "m0031zz1", "kind": "programme"}, {"vpid": "x", "kind": "ident"}]}}]});
        let (t, s, img, v) = playlist_versions(&pl);
        assert_eq!((t.as_deref(), s.as_deref()), (Some("Beechgrove"), Some("S")));
        assert_eq!(image(&img.unwrap()), "https://ichef.bbci.co.uk/images/ic/raw/p0p9xbtp.jpg");
        assert_eq!(v.iter().map(|x| x.0.as_str()).collect::<Vec<_>>(), vec!["m0031zhm", "m0031zz1"]);
        let html = r#"<div class="programme programme--clip block-link" data-pid="p0320czs"></div>
            <li class="pagination__next">
              <a href="?page=2" rel="next">"#;
        assert_eq!(listing_page(html), (vec!["p0320czs".to_string()], Some("?page=2".to_string())));
        assert_eq!(article_clips(html), vec!["p0320czs".to_string()]);
        let prog = serde_json::json!({"slices": [{"id": "b094m5t9-structural-1-p02z7zgj"}, {"id": "b094m5t9-structural-2-b094m6nv"}]});
        assert_eq!(slice_id(&prog, "b094m6nv"), "b094m5t9-structural-2-b094m6nv");
        assert_eq!(slice_id(&prog, "x"), "x");
        let eps = serde_json::json!({"entities": {"results": [{"episode": {"id": "m0031zhn", "subtitle": {"default": "2026: Episode 26"}}}]}});
        assert_eq!(episode_entries(&eps)[0].url, "https://www.bbc.co.uk/iplayer/episode/m0031zhn");
        let grp = serde_json::json!({"elements": [{"id": "m00122lx", "title": "Sounds of Scotland"}]});
        assert_eq!(group_entries(&grp)[0].title.as_deref(), Some("Sounds of Scotland"));
        assert_eq!(markup_vpid(r#"<div data-media-vpid="p02abcde">"#).as_deref(), Some("p02abcde"));
    }
}
