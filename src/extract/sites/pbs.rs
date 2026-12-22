//! PBS and its member stations: video pages (`pbs.org/video/<slug>/`, `<station>/video/<id>/`), programme and article
//! pages with an embedded player (PBS News Hour, WGBH/Frontline/NOVA, Thirteen, PBS SoCal, ...), Frontline's tabbed
//! multi-part films (a playlist), the players themselves (`player.pbs.org/{widget/partnerplayer,partnerplayer,
//! portalplayer,viralplayer}/<id>`), and PBS KIDS (`pbskids.org/video(s/watch)/<show|slug>/<id>`). The player page's
//! `videoBridge` data lists the encodings; each resolves through PBS's redirect service to an HLS playlist or an MP4
//! file. Captions come as WebVTT, SRT and DFXP. Most full programmes (and PBS KIDS) play only in the US.

use crate::extract::util::{host, html_unescape, jnum, jstr, json_after, json_after_re, json_at, meta, path_parts, unix_from_iso, date_from_unix};
use crate::extract::{Chapter, Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle, Thumbnail};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

/// The hosts of PBS and the member stations whose sites run the PBS player (yt-dlp's `_STATIONS`), without `www.`.
const STATIONS: &[&str] = &[
    "video.pbs.org", "pbs.org", "player.pbs.org", "video.aptv.org", "video.gpb.org", "video.mpbonline.org", "video.wnpt.org",
    "video.wfsu.org", "video.wsre.org", "video.wtcitv.org", "video.pba.org", "video.alaskapublic.org", "video.azpbs.org",
    "portal.knme.org", "video.vegaspbs.org", "watch.aetn.org", "video.ket.org", "video.wkno.org", "video.lpb.org",
    "videos.oeta.tv", "video.optv.org", "watch.wsiu.org", "video.keet.org", "pbs.kixe.org", "video.kpbs.org",
    "video.kqed.org", "vids.kvie.org", "video.pbssocal.org", "pbssocal.org", "video.valleypbs.org", "video.cptv.org",
    "watch.knpb.org", "video.soptv.org", "video.rmpbs.org", "video.kenw.org", "video.kued.org", "video.wyomingpbs.org",
    "video.cpt12.org", "video.kbyueleven.org", "video.thirteen.org", "thirteen.org", "video.wgbh.org", "video.wgby.org",
    "watch.njtvonline.org", "watch.wliw.org", "video.mpt.tv", "watch.weta.org", "video.whyy.org", "video.wlvt.org",
    "video.wvpt.net", "video.whut.org", "video.wedu.org", "video.wgcu.org", "video.wpbt2.org", "video.wucftv.org",
    "video.wuft.org", "watch.wxel.org", "video.wlrn.org", "video.wusf.usf.edu", "video.scetv.org", "video.unctv.org",
    "video.pbshawaii.org", "video.idahoptv.org", "video.ksps.org", "watch.opb.org", "watch.nwptv.org",
    "video.will.illinois.edu", "video.networkknowledge.tv", "video.wttw.com", "video.iptv.org", "video.ninenet.org",
    "video.wfwa.org", "video.wfyi.org", "video.mptv.org", "video.wnin.org", "video.wnit.org", "video.wpt.org",
    "video.wvut.org", "video.weiu.net", "video.wqpt.org", "video.wycc.org", "video.wipb.org", "video.indianapublicmedia.org",
    "watch.cetconnect.org", "video.thinktv.org", "video.wbgu.org", "video.wgvu.org", "video.netnebraska.org",
    "video.pioneer.org", "watch.sdpb.org", "video.tpt.org", "watch.ksmq.org", "watch.kpts.org", "watch.ktwu.org",
    "watch.easttennesseepbs.org", "video.wcte.tv", "video.wljt.org", "video.wosu.org", "video.woub.org",
    "video.wvpublic.org", "video.wkyupbs.org", "video.kera.org", "video.mpbn.net", "video.mountainlake.org",
    "video.nhptv.org", "video.vpt.org", "video.witf.org", "watch.wqed.org", "video.wmht.org", "video.deltabroadcasting.org",
    "video.dptv.org", "video.wcmu.org", "video.wkar.org", "wnmuvideo.nmu.edu", "video.wdse.org", "video.wgte.org",
    "video.lptv.org", "video.kmos.org", "watch.montanapbs.org", "video.krwg.org", "video.kacvtv.org", "video.kcostv.org",
    "video.wcny.org", "video.wned.org", "watch.wpbstv.org", "video.wskg.org", "video.wxxi.org", "video.wpsu.org",
    "on-demand.wvia.org", "video.wtvi.org", "video.westernreservepublicmedia.org", "video.ideastream.org",
    "video.kcts9.org", "video.basinpbs.org", "video.houstonpbs.org", "video.klrn.org", "video.klru.tv", "video.wtjx.org",
    "video.ideastations.org", "video.kbtc.org",
];

/// What a PBS link names.
#[derive(Debug, PartialEq)]
enum Target {
    /// A media (TP media) id.
    Id(String),
    /// A `partnerplayer/<token>` player page whose media id is read from it.
    Player(String),
    /// A page whose player the extractor looks for (display id = last path segment).
    Page(String),
    /// A PBS KIDS video.
    Kids(String),
}

fn target(url: &str) -> Option<Target> {
    let h = host(url);
    let p = path_parts(url);
    let ps: Vec<&str> = p.iter().map(String::as_str).collect();
    if h == "pbskids.org" {
        return match ps.as_slice() {
            ["video", _, id] | ["videos", "watch", _, id] if id.chars().all(|c| c.is_ascii_digit()) => Some(Target::Kids(id.to_string())),
            _ => None,
        };
    }
    if matches!(h.as_str(), "video.pbs.org" | "player.pbs.org") {
        match ps.as_slice() {
            ["widget", "partnerplayer", id, ..] | ["partnerplayer", id, ..] => {
                return Some(if id.chars().all(|c| c.is_ascii_digit()) { Target::Id(id.to_string()) } else { Target::Player(url.to_string()) });
            }
            _ => {}
        }
    }
    if !STATIONS.contains(&h.as_str()) {
        return None;
    }
    if let [kind, id, ..] = ps.as_slice() {
        if matches!(*kind, "viralplayer" | "portalplayer" | "video") && !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()) {
            return Some(Target::Id(id.to_string()));
        }
    }
    // `(?:[^/?#]+/){1,5}<presumptive id>(.html)?/?`
    if (2..=6).contains(&ps.len()) {
        let last = ps[ps.len() - 1];
        return Some(Target::Page(last.trim_end_matches(".html").to_string()));
    }
    None
}

pub fn matches(url: &str) -> bool {
    target(url).is_some()
}

/// The media id a PBS page's player plays.
fn page_media_id(html: &str) -> Option<String> {
    static RES: OnceLock<Vec<Regex>> = OnceLock::new();
    let res = RES.get_or_init(|| {
        [
            r"div\s*:\s*'videoembed'\s*,\s*mediaid\s*:\s*'(\d+)'",
            r#"class="coveplayerid">([^<]+)<"#,
            r#"<section[^>]+data-coveid="(\d+)""#,
            r#"\sclass="passportcoveplayer"[^>]*\sdata-media="(\d+)"#,
            r#"<input type="hidden" id="pbs_video_id_[0-9]+" value="([0-9]+)"/>"#,
            r"(?s)window\.PBS\.playerConfig\s*=\s*\{.*?id\s*:\s*'([0-9]+)',",
            r#"<div[^>]+\bdata-cove-id=["'](\d+)"#,
            r#"<iframe[^>]+\bsrc=["'](?:https?:)?//(?:video|player)\.pbs\.org/widget/partnerplayer/(\d+)"#,
            r#"videoTPMediaId\\?"\s*:\s*\\?"(\d+)"#,
            r"\bhttps?://player\.pbs\.org/[\w-]+player/(\d+)",
        ]
        .iter()
        .map(|p| Regex::new(p).unwrap())
        .collect()
    });
    res.iter().find_map(|re| re.captures(html).map(|c| c[1].trim().to_string()))
}

/// The parts of a Frontline film shown as tabs (each its own media id).
fn tabbed_parts(html: &str) -> Vec<String> {
    static RES: OnceLock<[Regex; 2]> = OnceLock::new();
    let res = RES.get_or_init(|| {
        [
            Regex::new(r#"<div[^>]+class="videotab[^"]*"[^>]+vid="(\d+)""#).unwrap(),
            Regex::new(r#"<a[^>]+href=["']#(?:video-|part)\d+["'][^>]+data-cove[Ii]d=["'](\d+)"#).unwrap(),
        ]
    });
    for re in res {
        let mut out: Vec<String> = Vec::new();
        for c in re.captures_iter(html) {
            if !out.contains(&c[1].to_string()) {
                out.push(c[1].to_string());
            }
        }
        if !out.is_empty() {
            return out;
        }
    }
    Vec::new()
}

/// A `partnerplayer` iframe on the page.
fn page_player_iframe(html: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"(?s)<iframe[^>]*?\bsrc=["']([^"']*?partnerplayer[^"']*)["']"#).unwrap());
    re.captures(html).map(|c| {
        let u = html_unescape(&c[1]);
        if u.starts_with("//") { format!("https:{u}") } else { u }
    })
}

/// The `window.videoBridge = {...}` (or older `PBS.videoData = {...}`) object of a player page.
fn video_bridge(html: &str) -> Option<Value> {
    for marker in ["window.videoBridge", "PBS.videoData"] {
        if let Some(i) = html.find(marker) {
            let rest = &html[i + marker.len()..];
            let eq = rest.find('=')?;
            if let Some(v) = json_at(rest, eq + 1) {
                return Some(v);
            }
        }
    }
    None
}

fn encodings(info: &Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for k in ["recommended_encoding", "alternate_encoding"] {
        if let Some(u) = jstr(&info[k], &["url"]) {
            out.push(u);
        }
    }
    for e in info["encodings"].as_array().into_iter().flatten() {
        if let Some(u) = e.as_str().filter(|u| u.starts_with("http")) {
            out.push(u.to_string());
        }
    }
    out.dedup();
    out
}

/// The player page's chapters (`chapters` in its data, else `chapters.push({...})` calls), times in milliseconds.
fn chapters(info: &Value, player_html: &str) -> Vec<Chapter> {
    let mut raw: Vec<Value> = info["chapters"].as_array().cloned().unwrap_or_default();
    if raw.is_empty() {
        let mut rest = player_html;
        while let Some(i) = rest.find("chapters.push(") {
            if let Some(v) = json_at(rest, i + "chapters.push(".len()) {
                raw.push(v);
            }
            rest = &rest[i + 1..];
        }
    }
    raw.iter()
        .filter_map(|c| {
            let start = jnum(c, &["start_time"])? / 1000.0;
            let dur = jnum(c, &["duration"])? / 1000.0;
            Some(Chapter { start_time: start, end_time: start + dur, title: jstr(c, &["title"]).unwrap_or_default() })
        })
        .collect()
}

/// yt-dlp's `US_RATINGS` on the part after the last `-` (`TV-PG` -> `PG`).
fn age_limit(rating: &str) -> Option<u32> {
    match rating.rsplit('-').next()? {
        "G" => Some(0),
        "PG" => Some(10),
        "13" if rating.ends_with("PG-13") => Some(13),
        "R" => Some(16),
        "NC" | "17" => Some(18),
        _ => None,
    }
}

/// One PBS redirect link (`urs.pbs.org/redirect/...`) resolved to the stream it points at.
async fn resolve_redirect(http: &Http, u: &str) -> Result<Option<String>> {
    let sep = if u.contains('?') { '&' } else { '?' };
    let r = http.get_json(&format!("{u}{sep}format=json"), &[]).await?;
    if jstr(&r, &["status"]).as_deref() == Some("error") {
        let code = jnum(&r, &["http_code"]).unwrap_or(0.0) as u32;
        let msg = jstr(&r, &["message"]).unwrap_or_else(|| "not available".into());
        return Err(match code {
            403 => ExtractError::new("GEO_BLOCKED", "PBS: this video is not available in your region (PBS streams it only in the US)"),
            410 => ExtractError::unavailable("PBS: this video has expired"),
            101 => ExtractError::unavailable("PBS: this video is not yet available"),
            _ => ExtractError::unavailable(format!("PBS: {msg}")),
        });
    }
    Ok(jstr(&r, &["url"]))
}

/// A resolved stream as a format (HLS playlist, or an MP4 whose name carries its height and bitrate).
fn stream_format(file: &str, n: usize) -> Format {
    let path = file.split('?').next().unwrap_or(file);
    if path.ends_with(".m3u8") {
        return Format::hls("hls", file);
    }
    let mut f = Format::http(&format!("http-{n}"), file, "mp4");
    static RES: OnceLock<Regex> = OnceLock::new();
    let re = RES.get_or_init(|| Regex::new(r"-(\d+)p-(\d+)k\.mp4$").unwrap());
    if let Some(c) = re.captures(path) {
        f.height = c[1].parse().ok();
        f.tbr = c[2].parse().ok();
        f.format_id = format!("http-{}p", &c[1]);
    }
    f
}

/// The media id a `partnerplayer/<token>` player page plays.
async fn player_page_id(http: &Http, url: &str) -> Result<String> {
    let (_, html) = http.get_text(url, &[]).await?;
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"<div\s+id=["']video_(\d+)"#).unwrap());
    if let Some(c) = re.captures(&html) {
        return Ok(c[1].to_string());
    }
    let v = video_bridge(&html).unwrap_or(Value::Null);
    v.get("id")
        .or_else(|| v.get("contentID"))
        .and_then(|x| match x {
            Value::String(s) => Some(s.clone()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        })
        .ok_or_else(|| ExtractError::unavailable("PBS: no video in this player"))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let t = target(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let mut page_desc = None;
    let mut upload_date = None;
    let id = match t {
        Target::Kids(id) => return extract_kids(http, url, &id).await,
        Target::Id(id) => id,
        Target::Player(u) => player_page_id(http, &u).await?,
        Target::Page(display_id) => {
            let (_, html) = http.get_text(url, &[]).await?;
            // Station sites behind AWS WAF answer a bot check with an empty 202.
            if html.trim().is_empty() {
                return Err(ExtractError::blocked(&host(url)));
            }
            page_desc = meta(&html, &["og:description", "description"]).map(|d| d.trim().to_string());
            static AIR: OnceLock<Regex> = OnceLock::new();
            let air = AIR.get_or_init(|| Regex::new(r#"<input type="hidden" id="air_date_[0-9]+" value="([^"]+)""#).unwrap());
            upload_date = air.captures(&html).and_then(|c| unix_from_iso(&c[1])).map(date_from_unix);
            let parts = tabbed_parts(&html);
            if !parts.is_empty() {
                let entries = parts
                    .iter()
                    .map(|v| Entry { url: format!("https://video.pbs.org/video/{v}/"), id: Some(v.clone()), ..Default::default() })
                    .collect();
                let title = meta(&html, &["og:title"]).unwrap_or_else(|| display_id.clone());
                return Ok(Extracted::Playlist(Playlist { id: display_id, title, extractor: "pbs".into(), webpage_url: url.to_string(), uploader: None, entries }));
            }
            match page_media_id(&html) {
                Some(id) => id,
                None => {
                    let player = page_player_iframe(&html).or_else(|| meta(&html, &["og:url"]));
                    match player.as_deref().and_then(target) {
                        Some(Target::Id(id)) => id,
                        Some(Target::Player(u)) => player_page_id(http, &u).await?,
                        _ => return Err(ExtractError::unavailable("PBS: no video on this page")),
                    }
                }
            }
        }
    };
    let mut info = Value::Null;
    let mut urls: Vec<String> = Vec::new();
    let mut chaps: Vec<Chapter> = Vec::new();
    let mut not_available = false;
    for page in ["widget/partnerplayer", "portalplayer"] {
        let Ok((_, html)) = http.get_text(&format!("https://player.pbs.org/{page}/{id}/"), &[]).await else { continue };
        match video_bridge(&html) {
            Some(v) => {
                for u in encodings(&v) {
                    if !urls.contains(&u) {
                        urls.push(u);
                    }
                }
                if chaps.is_empty() {
                    chaps = chapters(&v, &html);
                }
                if info.is_null() {
                    info = v;
                }
            }
            None => not_available |= html.contains("video-error"),
        }
    }
    if info.is_null() {
        let why = if not_available { "PBS: this video is not available here (PBS shows most programmes only in the US)" } else { "PBS: no player data" };
        return Err(ExtractError::unavailable(why));
    }
    if info["has_drm"].as_bool() == Some(true) && urls.is_empty() {
        return Err(ExtractError::drm("PBS"));
    }
    let mut formats = Vec::new();
    for (n, u) in urls.iter().enumerate() {
        let Some(file) = resolve_redirect(http, u).await? else { continue };
        let f = stream_format(&file, n);
        if !formats.iter().any(|g: &Format| g.url == f.url) {
            formats.push(f);
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("PBS: no streams for this video"));
    }
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    if let Some(cc) = info["cc"].as_object() {
        for (kind, u) in cc {
            let Some(u) = u.as_str() else { continue };
            let ext = match kind.as_str() {
                "WebVTT" => "vtt",
                "SRT" => "srt",
                "DFXP" => "ttml",
                _ => continue,
            };
            subtitles.entry("en".into()).or_default().push(Subtitle { url: u.into(), ext: ext.into(), name: None });
        }
    }
    let raw_title = jstr(&info, &["title"]).unwrap_or(id.clone());
    let title = match jstr(&info, &["program", "title"]) {
        Some(p) => {
            let rest = raw_title.strip_prefix(&p).map(|r| r.trim_start_matches([' ', '-', ':'])).unwrap_or(&raw_title);
            format!("{p} - {rest}")
        }
        None => raw_title,
    };
    let thumb = jstr(&info, &["image_url"]);
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: html_unescape(&title),
        extractor: "pbs".into(),
        webpage_url: url.to_string(),
        description: jstr(&info, &["description"])
            .or_else(|| jstr(&info, &["long_description"]))
            .or_else(|| jstr(&info, &["short_description"]))
            .or_else(|| jstr(&info, &["program", "description"]))
            .or(page_desc),
        channel: jstr(&info, &["program", "title"]),
        duration: jnum(&info, &["duration"]),
        age_limit: jstr(&info, &["rating"]).as_deref().and_then(age_limit),
        upload_date,
        thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), width: None, height: None }).collect(),
        thumbnail: thumb,
        formats,
        subtitles,
        chapters: chaps,
        ..Default::default()
    }))
}

/// PBS KIDS: the page's `window._PBS_KIDS_DEEPLINK` (older pages) or its Next.js `videoData` (current pages).
async fn extract_kids(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let (page_url, html) = http.get_text(url, &[]).await?;
    if let Some(deep) = json_after_re(&html, deeplink_marker()) {
        let v = &deep["video_obj"];
        let m3u8 = jstr(v, &["URI"]).ok_or_else(|| ExtractError::unavailable("PBS KIDS: no stream for this video"))?;
        return Ok(Extracted::Video(Media {
            id: id.to_string(),
            title: jstr(v, &["title"]).unwrap_or_else(|| id.to_string()),
            extractor: "pbs:kids".into(),
            webpage_url: page_url,
            description: jstr(v, &["description"]),
            channel: jstr(&deep, &["show_slug"]),
            duration: jnum(v, &["duration"]),
            upload_date: jstr(v, &["air_date"]).and_then(|d| unix_from_iso(&d)).map(date_from_unix),
            formats: vec![Format::hls("hls", &m3u8)],
            ..Default::default()
        }));
    }
    let next = json_after(&html, "id=\"__NEXT_DATA__\" type=\"application/json\">")
        .or_else(|| {
            static NEXT: OnceLock<Regex> = OnceLock::new();
            json_after_re(&html, NEXT.get_or_init(|| Regex::new(r#"<script[^>]+id="__NEXT_DATA__"[^>]*>"#).unwrap()))
        })
        .ok_or_else(|| ExtractError::parse("PBS KIDS: no video data in the page"))?;
    let vd = next.pointer("/props/pageProps/videoData").ok_or_else(|| ExtractError::unavailable("PBS KIDS: video not found"))?;
    let asset = &vd["mediaManagerAsset"];
    let videos = kids_videos(asset);
    if asset["drm_enabled"].as_bool() == Some(true) && videos.iter().all(|(_, _, drm)| *drm) {
        return Err(ExtractError::drm("PBS KIDS"));
    }
    let mut formats = Vec::new();
    for (n, (profile, u, drm)) in videos.iter().enumerate() {
        if *drm {
            continue;
        }
        let Some(file) = resolve_redirect(http, u).await? else { continue };
        let mut f = stream_format(&file, n);
        if f.protocol != crate::extract::Protocol::M3u8 {
            f.format_id = format!("http-{}", profile.trim_start_matches("mp4-"));
            if f.height.is_none() {
                f.height = profile.rsplit('-').next().and_then(|q| q.strip_suffix('p')).and_then(|h| h.parse().ok());
            }
        }
        formats.push(f);
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("PBS KIDS: no streams for this video"));
    }
    let thumb = asset["images"]
        .as_array()
        .and_then(|a| a.iter().find_map(|i| jstr(i, &["image"])));
    let show = vd["properties"].as_array().and_then(|a| a.first()).cloned().unwrap_or(Value::Null);
    let ts = jnum(vd, &["dateCreated"]).map(|t| t as i64);
    Ok(Extracted::Video(Media {
        id: jstr(asset, &["legacy_tp_media_id"]).unwrap_or_else(|| id.to_string()),
        title: jstr(asset, &["title"]).or_else(|| jstr(vd, &["title"])).unwrap_or_else(|| id.to_string()),
        extractor: "pbs:kids".into(),
        webpage_url: page_url,
        description: jstr(asset, &["description_long"]).or_else(|| jstr(asset, &["description_short"])),
        channel: jstr(&show, &["slug"]),
        duration: jnum(asset, &["duration"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), width: None, height: None }).collect(),
        thumbnail: thumb,
        formats,
        ..Default::default()
    }))
}

fn deeplink_marker() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"window\._PBS_KIDS_DEEPLINK\s*=").unwrap())
}

/// (profile, redirect link, needs DRM) of each rendition of a PBS KIDS media asset, HLS first.
fn kids_videos(asset: &Value) -> Vec<(String, String, bool)> {
    let mut v: Vec<(String, String, bool)> = asset["videos"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| {
            let drm = !x["widevine_license"].is_null() || !x["fairplay_license"].is_null();
            Some((jstr(x, &["profile"]).unwrap_or_default(), jstr(x, &["url"])?, drm))
        })
        .collect();
    v.sort_by_key(|(p, _, _)| !p.starts_with("hls"));
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_data() {
        assert!(matches("https://www.pbs.org/newshour/show/amy-walter-and-jasmine-wright-on-johnsons-record-as-speaker"));
        assert!(matches("https://player.pbs.org/widget/partnerplayer/3116272447/"));
        assert!(!matches("https://www.pbs.org/"));
        assert_eq!(page_media_id(r#"<iframe src="https://player.pbs.org/widget/partnerplayer/3116272447/?start=0">"#).as_deref(), Some("3116272447"));
        assert_eq!(page_media_id(r#"{\"videoTPMediaId\":\"2365671522\"}"#).as_deref(), Some("2365671522"));
        let v = video_bridge("<script>window.videoBridge = {\"title\":\"x\",\"encodings\":[\"https://urs.pbs.org/redirect/a/\"]};</script>").unwrap();
        assert_eq!(encodings(&v), vec!["https://urs.pbs.org/redirect/a/"]);
    }

    #[test]
    fn station_and_player_shapes() {
        assert_eq!(target("http://watch.knpb.org/video/2365616055/"), Some(Target::Id("2365616055".into())));
        assert_eq!(target("https://player.pbs.org/portalplayer/3004638221/?uid="), Some(Target::Id("3004638221".into())));
        assert_eq!(target("http://player.pbs.org/widget/partnerplayer/2365297708/?start=0&end=0"), Some(Target::Id("2365297708".into())));
        assert!(matches!(target("https://player.pbs.org/partnerplayer/tOz9tM5ljOXQqIIWke53UA==/"), Some(Target::Player(_))));
        assert_eq!(target("https://www.pbssocal.org/shows/newshour/clip/capehart-johnson-1715984001"), Some(Target::Page("capehart-johnson-1715984001".into())));
        assert_eq!(target("https://www.thirteen.org/programs/the-woodwrights-shop/carving-away-with-mary-may-tioglz/"), Some(Target::Page("carving-away-with-mary-may-tioglz".into())));
        assert_eq!(target("http://www.pbs.org/wgbh/nova/earth/killer-typhoon.html"), Some(Target::Page("killer-typhoon".into())));
        assert_eq!(target("https://www.pbs.org/video/caregiving"), Some(Target::Page("caregiving".into())));
        assert_eq!(target("https://pbskids.org/video/molly-of-denali/3030407927"), Some(Target::Kids("3030407927".into())));
        assert_eq!(target("https://pbskids.org/videos/watch/wild-kratts-a-creature-christmas/29711"), Some(Target::Kids("29711".into())));
        assert_eq!(target("https://pbskids.org/videos"), None);
        assert_eq!(target("https://example.org/a/b"), None);
        assert_eq!(target("https://www.pbs.org/a/b/c/d/e/f/g"), None);
    }

    #[test]
    fn page_bits() {
        let html = r#"<div class="videotab active" data-x="1" vid="2365"></div><div class="videotab" data-x="1" vid="2366"></div>"#;
        assert_eq!(tabbed_parts(html), vec!["2365", "2366"]);
        assert_eq!(page_media_id("window.PBS.playerConfig = {\n type: 'x',\n id: '2365006249',\n}").as_deref(), Some("2365006249"));
        assert_eq!(page_player_iframe(r#"<iframe width="1" src="//player.pbs.org/partnerplayer/abc==/"></iframe>"#).as_deref(), Some("https://player.pbs.org/partnerplayer/abc==/"));
        let c = chapters(&serde_json::json!({"chapters": [{"start_time": 0, "duration": 61000, "title": "One"}]}), "");
        assert_eq!(c, vec![Chapter { start_time: 0.0, end_time: 61.0, title: "One".into() }]);
        let c = chapters(&Value::Null, r#"chapters.push({"start_time": 1000, "duration": 2000, "title": "A"});"#);
        assert_eq!(c.len(), 1);
        assert_eq!(age_limit("TV-PG"), Some(10));
        assert_eq!(age_limit("TV-G"), Some(0));
        assert_eq!(age_limit("TV-14"), None);
        let f = stream_format("https://ga.video.cdn.pbs.org/videos/x/a-720p-3000k.mp4", 1);
        assert_eq!((f.height, f.format_id.as_str()), (Some(720), "http-720p"));
    }

    #[test]
    fn kids_assets() {
        let a = serde_json::json!({"videos": [
            {"profile": "mp4-16x9-720p", "url": "https://urs.pbs.org/redirect/b/", "widevine_license": null},
            {"profile": "hls-16x9-720p", "url": "https://urs.pbs.org/redirect/a/", "widevine_license": null},
            {"profile": "hls-drm", "url": "https://urs.pbs.org/redirect/c/", "widevine_license": "https://lic"}
        ]});
        let v = kids_videos(&a);
        assert_eq!(v[0].0, "hls-16x9-720p");
        assert!(v.iter().any(|x| x.2));
        assert!(deeplink_marker().is_match("window._PBS_KIDS_DEEPLINK = {"));
    }
}
