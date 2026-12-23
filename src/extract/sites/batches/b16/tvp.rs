//! Telewizja Polska: the player API (`tvp.pl/sess/TVPlayer2/api.php?id=<id>&@method=getTvpConfig`, JSONP) behind
//! embeds (`/sess/tvplayer.php?object_id=`, `/sess/TVPlayer2/embed.php?ID=`, `/shared/details.php?object_id=`), the
//! live channels (`stream.tvp.pl/?channel_id=<id>`), VOD (`vod.tvp.pl/<category>,<n>/<slug>,<id>` through
//! `vod.tvp.pl/api/products`, series `...-odcinki,<id>` as playlists of their episodes) and the portal pages
//! (`tvp.pl`, `tvp.info`, regional sites, `tvpworld.com`, `swipeto.pl`), which name a player id or list videos.
//! Programmes limited to Poland answer GEO_BLOCKED; paid ones LOGIN_REQUIRED; DRM-only DRM_PROTECTED.

use crate::extract::util::{html_unescape, json_after, json_at, jnum, jstr, meta, url_ext};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

#[derive(Debug, PartialEq)]
enum Target {
    Embed(String),
    Stream(String),
    VodVideo { live: bool, id: String },
    VodSeries(String),
    Page(String),
}

fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).unwrap())
}

fn target(url: &str) -> Option<Target> {
    static EMBED: OnceLock<Regex> = OnceLock::new();
    static STREAM: OnceLock<Regex> = OnceLock::new();
    static SERIES: OnceLock<Regex> = OnceLock::new();
    static VOD: OnceLock<Regex> = OnceLock::new();
    static PAGE: OnceLock<Regex> = OnceLock::new();
    let embed = re(
        &EMBED,
        r"^https?://(?:[^/]+\.)?(?:tvp(?:parlament)?\.pl|tvp\.info|tvpworld\.com|swipeto\.pl)/(?:sess/(?:tvplayer\.php\?.*?object_id|TVPlayer2/(?:embed|api)\.php\?.*[Ii][Dd])|shared/details\.php\?.*?object_id)=(\d+)",
    );
    if let Some(c) = embed.captures(url) {
        return Some(Target::Embed(c[1].to_string()));
    }
    let stream = re(&STREAM, r"^https?://(?:tvpstream\.vod|stream)\.tvp\.pl/(?:\?(?:[^&]+[&;])*channel_id=)?(\d*)");
    if let Some(c) = stream.captures(url) {
        return Some(Target::Stream(c[1].to_string()));
    }
    let series = re(&SERIES, r"^https?://vod\.tvp\.pl/[a-z\d-]+,\d+/[a-z\d-]+-odcinki,(\d+)(?:\?[^#]+)?(?:#.+)?$");
    if let Some(c) = series.captures(url) {
        return Some(Target::VodSeries(c[1].to_string()));
    }
    // `(?<!-odcinki)` before the optional episode part: the slug must not end in `-odcinki` unless an episode follows.
    let vod = re(&VOD, r"^https?://vod\.tvp\.pl/([a-z\d-]+,\d+)/([a-z\d-]+?)(-odcinki,\d+/odcinek--?\d+,S-?\d+E-?\d+)?,(\d+)/?(?:[?#]|$)");
    if let Some(c) = vod.captures(url) {
        if c.get(3).is_some() || !c[2].ends_with("-odcinki") {
            return Some(Target::VodVideo { live: &c[1] == "live,1", id: c[4].to_string() });
        }
    }
    let page = re(&PAGE, r"^https?://(?:[^/]+\.)?(?:tvp(?:parlament)?\.(?:pl|info)|tvpworld\.com|swipeto\.pl)/((?:[^/?#]+/)*)(\d+)(?:[/?#]|$)");
    if let Some(c) = page.captures(url) {
        // `(?:(?!\d+/)[^/]+/)*`: no all-digit directory before the id.
        let dirs_ok = c[1].split('/').filter(|d| !d.is_empty()).all(|d| !d.bytes().all(|b| b.is_ascii_digit()));
        if dirs_ok {
            return Some(Target::Page(c[2].to_string()));
        }
    }
    None
}

pub fn matches(url: &str) -> bool {
    target(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match target(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Target::Embed(id) => embed(http, &id).await.map(Extracted::Video),
        Target::Stream(id) => stream(http, &id).await,
        Target::VodVideo { live, id } => vod_video(http, url, live, &id).await,
        Target::VodSeries(id) => vod_series(http, url, &id).await,
        Target::Page(id) => page(http, url, &id).await,
    }
}

fn embed_url(id: &str) -> String {
    format!("https://www.tvp.pl/sess/TVPlayer2/embed.php?ID={id}")
}

/// The player API's JSONP answer (`cb({...})`, or `cb(null, [{"desc": ...}])` for an error).
fn parse_jsonp(text: &str) -> Result<Value> {
    let start = text.find("cb(").ok_or_else(|| ExtractError::parse("TVP: unexpected player answer"))? + 3;
    let rest = text[start..].trim_start();
    if let Some(err) = rest.strip_prefix("null,") {
        let desc = json_at(err, 0).and_then(|v| v.get(0).and_then(|e| jstr(e, &["desc"])));
        return Err(match desc.as_deref() {
            Some("Obiekt wymaga płatności") => ExtractError::login("TVP: this video requires payment and signing in"),
            Some(d) => ExtractError::unavailable(format!("TVP: {d}")),
            None => ExtractError::unavailable("TVP: the player refused this video"),
        });
    }
    json_at(text, start).ok_or_else(|| ExtractError::parse("TVP: unreadable player answer"))
}

fn embed_formats(content: &Value) -> (Vec<Format>, bool) {
    let live = content["info"]["isLive"].as_bool() == Some(true);
    let mut out = Vec::new();
    let mut drm = false;
    for (n, f) in content["files"].as_array().into_iter().flatten().enumerate() {
        let Some(u) = jstr(f, &["url"]).filter(|u| u.starts_with("http")) else { continue };
        if !f["protection"].is_null() && f.get("protection").is_some() {
            drm = true;
            continue;
        }
        let ext = url_ext(&u).unwrap_or_default();
        if ext == "m3u8" {
            out.push(Format::hls(&format!("hls-{n}"), &u));
        } else if ext == "mpd" {
            if !live {
                out.push(Format::dash(&format!("dash-{n}"), &u));
            }
        } else if ext == "f4m" || u.ends_with(".ism/manifest") || u.ends_with(".ism/Manifest") {
            // HDS and Smooth Streaming: the HLS rendition of the same file is listed too.
        } else {
            let mut fm = Format::http(&format!("direct-{n}"), &u, if ext.is_empty() { "mp4" } else { &ext });
            let q = &f["quality"];
            fm.fps = jnum(q, &["fps"]);
            fm.tbr = jnum(q, &["bitrate"]).map(|b| b / 1000.0);
            fm.width = jnum(q, &["width"]).map(|w| w as u32);
            fm.height = jnum(q, &["height"]).map(|h| h as u32);
            out.push(fm);
        }
    }
    (out, drm)
}

async fn embed(http: &Http, id: &str) -> Result<Media> {
    let api = format!("https://www.tvp.pl/sess/TVPlayer2/api.php?id={id}&@method=getTvpConfig&@callback=cb");
    let (_, text) = http.get_text(&api, &[]).await?;
    let v = parse_jsonp(&text)?;
    let content = &v["content"];
    let info = &content["info"];
    if info["isGeoBlocked"].as_bool() == Some(true) {
        return Err(ExtractError::new("GEO_BLOCKED", "TVP: this video is only available in Poland"));
    }
    let (formats, drm) = embed_formats(content);
    if formats.is_empty() {
        return Err(if drm { ExtractError::drm("TVP") } else { ExtractError::unavailable("TVP: this video has no streams") });
    }
    let live = info["isLive"].as_bool() == Some(true);
    let mut title = ["subtitle", "title", "seoTitle"].iter().find_map(|k| jstr(info, &[k]).filter(|t| !t.is_empty())).unwrap_or_else(|| id.to_string());
    if jstr(info, &["vortalName"]).as_deref() == Some("vod") {
        title = format!("{}, {}", jstr(info, &["title"]).unwrap_or_default(), jstr(info, &["subtitle"]).unwrap_or_default());
    }
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for s in content["subtitles"].as_array().into_iter().flatten() {
        let Some(u) = jstr(s, &["url"]) else { continue };
        let lang = jstr(s, &["lang"]).unwrap_or_else(|| "und".into());
        subtitles.entry(lang).or_default().push(Subtitle { url: u, ext: jstr(s, &["type"]).unwrap_or_else(|| "vtt".into()), name: None });
    }
    let age = jnum(info, &["ageGroup", "minAge"]).map(|a| if a as u32 == 1 { 0 } else { a as u32 });
    let thumbnail = content["posters"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| jstr(p, &["src"]))
        .find(|u| !u.contains("{width}") && !u.contains("{height}"));
    Ok(Media {
        id: id.to_string(),
        title,
        extractor: "tvp:embed".into(),
        webpage_url: embed_url(id),
        description: ["description", "seoDescription"].iter().find_map(|k| jstr(info, &[k]).filter(|t| !t.is_empty())),
        thumbnail,
        age_limit: age,
        is_live: Some(live),
        duration: if live { None } else { jnum(info, &["duration"]) },
        formats,
        subtitles,
        ..Default::default()
    })
}

async fn stream(http: &Http, channel: &str) -> Result<Extracted> {
    let (_, html) = http.get_text(&format!("https://stream.tvp.pl/?channel_id={channel}"), &[]).await?;
    let channels = json_after(&html, "window.__channels =").ok_or_else(|| ExtractError::parse("TVP: no channel list"))?;
    let list = channels.as_array().cloned().unwrap_or_default();
    let on_air = |c: &&Value| c["items"].as_array().is_some_and(|a| a.iter().any(|i| i["is_live"].as_bool() == Some(true)));
    let ch = if channel.is_empty() {
        // The first channel on air (the first listed may have nothing live).
        list.iter().find(on_air).or(list.first())
    } else {
        list.iter().find(|c| jnum(c, &["id"]).map(|n| (n as u64).to_string()).as_deref() == Some(channel))
    }
    .ok_or_else(|| ExtractError::unavailable(format!("TVP: no channel {channel}")))?;
    let live_item = ch["items"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|i| i["is_live"].as_bool() == Some(true))
        .ok_or_else(|| ExtractError::unavailable("TVP: this channel is not on air"))?;
    let vid = jnum(live_item, &["video_id"]).map(|n| (n as u64).to_string()).or_else(|| jstr(live_item, &["video_id"])).ok_or_else(|| ExtractError::parse("TVP: no live video id"))?;
    let mut m = embed(http, &vid).await?;
    m.id = jnum(ch, &["id"]).map(|n| (n as u64).to_string()).unwrap_or(vid);
    if let Some(t) = jstr(live_item, &["title"]) {
        m.title = t;
    }
    m.channel = jstr(ch, &["title"]);
    m.is_live = Some(true);
    m.extractor = "tvp:stream".into();
    Ok(Extracted::Video(m))
}

const VOD_API: &str = "https://vod.tvp.pl/api/products";

async fn vod_api(http: &Http, resource: &str, query: &str) -> Result<Value> {
    let (status, v) = http.get_json_status(&format!("{VOD_API}/{resource}?lang=pl&platform=BROWSER{query}"), &[]).await?;
    if (200..300).contains(&status) {
        return Ok(v);
    }
    let code = jstr(&v, &["code"]).unwrap_or_default();
    let up = code.to_ascii_uppercase();
    Err(if up.contains("GEO") || up.contains("COUNTRY") {
        ExtractError::new("GEO_BLOCKED", format!("TVP VOD: {code} (available in Poland only)"))
    } else if up.contains("LOGIN") || up.contains("AUTH") || up.contains("SUBSCRIBER") || up.contains("PAYMENT") || status == 401 {
        ExtractError::login(format!("TVP VOD: {code}"))
    } else if status == 404 {
        ExtractError::unavailable(format!("TVP VOD: {code} (HTTP 404)"))
    } else {
        ExtractError::new("HTTP_STATUS", format!("TVP VOD said: {code} (HTTP {status})"))
    })
}

fn clean(s: &str) -> String {
    static TAGS: OnceLock<Regex> = OnceLock::new();
    html_unescape(re(&TAGS, r"<[^>]+>").replace_all(s, "").trim())
}

async fn vod_video(http: &Http, url: &str, live: bool, id: &str) -> Result<Extracted> {
    let meta_v = vod_api(http, &format!("{}/{id}", if live { "lives" } else { "vods" }), "").await?;
    let playlist = vod_api(http, &format!("{id}/videos/playlist"), "&videoType=MOVIE").await?;
    let mut formats = Vec::new();
    for (n, s) in playlist["sources"]["HLS"].as_array().into_iter().flatten().enumerate() {
        if let Some(src) = jstr(s, &["src"]) {
            formats.push(Format::hls(&format!("hls-{n}"), &src));
        }
    }
    for (n, s) in playlist["sources"]["DASH"].as_array().into_iter().flatten().enumerate() {
        if let Some(src) = jstr(s, &["src"]) {
            formats.push(Format::dash(&format!("dash-{n}"), &src));
        }
    }
    if formats.is_empty() {
        let drm = playlist["drm"].is_object() || playlist["sources"].as_object().is_some_and(|o| !o.is_empty());
        return Err(if drm { ExtractError::drm("TVP VOD") } else { ExtractError::unavailable("TVP VOD: this video has no streams") });
    }
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for s in playlist["subtitles"].as_array().into_iter().flatten() {
        let Some(u) = jstr(s, &["url"]) else { continue };
        subtitles.entry(jstr(s, &["language"]).unwrap_or_else(|| "und".into())).or_default().push(Subtitle { url: u, ext: "ttml".into(), name: None });
    }
    let thumbnail = meta_v["images"]
        .as_object()
        .into_iter()
        .flat_map(|o| o.values())
        .filter_map(Value::as_array)
        .flatten()
        .filter_map(|i| jstr(i, &["url"]))
        .map(|u| if u.starts_with("//") { format!("https:{u}") } else { u })
        .next();
    Ok(Extracted::Video(Media {
        id: jnum(&meta_v, &["id"]).map(|n| (n as u64).to_string()).unwrap_or_else(|| id.to_string()),
        title: jstr(&meta_v, &["title"]).unwrap_or_else(|| id.to_string()),
        extractor: "tvp:vod".into(),
        webpage_url: url.to_string(),
        description: jstr(&meta_v, &["lead"]).filter(|s| !s.is_empty()).or_else(|| jstr(&meta_v, &["description"])).map(|d| clean(&d)),
        age_limit: jnum(&meta_v, &["rating"]).map(|r| r as u32),
        duration: jnum(&meta_v, &["duration"]),
        channel: jstr(&meta_v, &["season", "serial", "title"]),
        thumbnail,
        is_live: Some(live),
        formats,
        subtitles,
        ..Default::default()
    }))
}


async fn vod_series(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let meta_v = vod_api(http, &format!("vods/serials/{id}"), "").await?;
    let seasons = vod_api(http, &format!("vods/serials/{id}/seasons"), "").await?;
    let mut entries = Vec::new();
    for s in seasons.as_array().into_iter().flatten() {
        let Some(sid) = jnum(s, &["id"]).map(|n| n as u64) else { continue };
        let eps = vod_api(http, &format!("vods/serials/{id}/seasons/{sid}/episodes"), "").await?;
        for e in eps.as_array().into_iter().flatten() {
            let Some(web) = jstr(e, &["webUrl"]) else { continue };
            let web = if web.starts_with('/') { format!("https://vod.tvp.pl{web}") } else { web };
            entries.push(Entry {
                url: web,
                id: jnum(e, &["id"]).map(|n| (n as u64).to_string()),
                title: jstr(e, &["title"]),
                duration: jnum(e, &["duration"]),
                uploader: None,
            });
        }
    }
    if entries.is_empty() {
        return Err(ExtractError::unavailable("TVP VOD: this series lists no episodes"));
    }
    Ok(Extracted::Playlist(Playlist {
        id: id.to_string(),
        title: jstr(&meta_v, &["title"]).map(|t| t.trim().to_string()).unwrap_or_else(|| id.to_string()),
        extractor: "tvp:vod:series".into(),
        webpage_url: url.to_string(),
        uploader: None,
        entries,
    }))
}

/// Where a portal's video object leads: its own page (`type: website`), a VOD link, or the player id.
fn vue_entry(v: &Value, page_id: &str) -> Option<Entry> {
    let id = jnum(v, &["_id"]).map(|n| (n as u64).to_string()).or_else(|| jstr(v, &["_id"])).unwrap_or_else(|| page_id.to_string());
    let own = jstr(v, &["url"]).filter(|u| u.starts_with("http"));
    let url = if jstr(v, &["type"]).as_deref() == Some("website") {
        own?
    } else if let Some(u) = own.filter(|u| matches!(target(u), Some(Target::VodSeries(_)) | Some(Target::VodVideo { .. }))) {
        u
    } else {
        embed_url(&id)
    };
    Some(Entry { url, id: Some(id), title: jstr(v, &["title"]), duration: jnum(v, &["duration"]), uploader: None })
}

fn vue_entries(wd: &Value, page_id: &str) -> Vec<Entry> {
    let mut out = Vec::new();
    if wd["latestVideo"].is_object() {
        out.extend(vue_entry(&wd["latestVideo"], page_id));
    }
    for k in ["videos", "items"] {
        for v in wd[k].as_array().into_iter().flatten() {
            out.extend(vue_entry(v, page_id));
        }
    }
    out
}

/// The player id named by a classic server-rendered page.
fn classic_video_id(html: &str) -> Option<String> {
    static RES: OnceLock<Vec<Regex>> = OnceLock::new();
    let res = RES.get_or_init(|| {
        [
            r#"<iframe[^>]+src="[^"]*?embed\.php\?(?:[^&]+&)*ID=(\d+)"#,
            r#"<iframe[^>]+src="[^"]*?object_id=(\d+)"#,
            r"object_id\s*:\s*'(\d+)'",
            r#"data-video-id="(\d+)""#,
            r"<script>\s*tvpabc\.video\.init\(\s*\d+,\s*(\d+)\s*\)\s*</script>",
        ]
        .iter()
        .map(|p| Regex::new(p).unwrap())
        .collect()
    });
    res.iter().find_map(|r| r.captures(html).map(|c| c[1].to_string()))
}

/// The player id of a single-page-app portal page (`/api/info/news?id=`: its `video`, or the page itself when it is
/// a video).
fn spa_video(data: &Value) -> Option<String> {
    let id_of = |v: &Value| jnum(v, &["_id"]).map(|n| (n as u64).to_string()).or_else(|| jstr(v, &["_id"]));
    if data["video"].is_object() {
        return jnum(&data["video"], &["video_id"]).map(|n| (n as u64).to_string()).or_else(|| id_of(&data["video"]));
    }
    jstr(data, &["type"]).filter(|t| t.eq_ignore_ascii_case("video")).and_then(|_| id_of(data))
}

async fn spa_video_id(http: &Http, page: &str, page_id: &str) -> Option<String> {
    let origin = crate::extract::util::origin(page)?;
    for kind in ["news", "video"] {
        if let Ok(v) = http.get_json(&format!("{origin}/api/info/{kind}?id={page_id}"), &[("Referer", page)]).await {
            if let Some(id) = spa_video(&v["data"]) {
                return Some(id);
            }
        }
    }
    None
}

async fn page(http: &Http, url: &str, page_id: &str) -> Result<Extracted> {
    let (final_url, html) = http.get_text(url, &[]).await?;
    if matches!(target(&final_url), Some(Target::VodSeries(_)) | Some(Target::VodVideo { .. })) {
        return Ok(Extracted::Url { url: final_url });
    }
    static VIDEO: OnceLock<Regex> = OnceLock::new();
    static SITE: OnceLock<Regex> = OnceLock::new();
    if let Some(v) = re(&VIDEO, r"window\.__(?:news|video)Data\s*=\s*").find(&html).and_then(|m| json_at(&html, m.end())) {
        let e = vue_entry(&v, page_id).ok_or_else(|| ExtractError::unavailable("TVP: no video on this page"))?;
        if e.url.contains("/sess/TVPlayer2/") {
            let id = e.id.clone().unwrap_or_else(|| page_id.to_string());
            let mut m = embed(http, &id).await?;
            if let Some(t) = jstr(&v, &["title"]) {
                m.title = t;
            }
            m.description = jstr(&v, &["lead"]).or(m.description);
            m.timestamp = jnum(&v, &["release_date_long"]).map(|t| (t / 1000.0) as i64);
            m.upload_date = m.timestamp.map(crate::extract::util::date_from_unix);
            m.webpage_url = url.to_string();
            m.extractor = "tvp".into();
            return Ok(Extracted::Video(m));
        }
        return Ok(Extracted::Url { url: e.url });
    }
    let site_re = re(&SITE, r"window\.__(?:website|directory)Data\s*=\s*");
    if let Some(wd) = site_re.find(&html).and_then(|m| json_at(&html, m.end())) {
        let mut entries = vue_entries(&wd, page_id);
        let total = jnum(&wd, &["items_total_count"]).unwrap_or(0.0);
        let per = jnum(&wd, &["items_per_page"]).unwrap_or(f64::MAX);
        if total > per {
            for p in 2..=50 {
                let sep = if url.contains('?') { '&' } else { '?' };
                let Ok((_, h)) = http.get_text(&format!("{url}{sep}page={p}"), &[]).await else { break };
                let Some(w) = site_re.find(&h).and_then(|m| json_at(&h, m.end())) else { break };
                if w["videos"].as_array().is_none_or(|a| a.is_empty()) && w["items"].as_array().is_none_or(|a| a.is_empty()) {
                    break;
                }
                entries.extend(vue_entries(&w, page_id));
            }
        }
        return Ok(Extracted::Playlist(Playlist {
            id: page_id.to_string(),
            title: jstr(&wd, &["title"]).unwrap_or_else(|| page_id.to_string()),
            extractor: "tvp".into(),
            webpage_url: url.to_string(),
            uploader: None,
            entries,
        }));
    }
    let mut id = classic_video_id(&html);
    if id.is_none() && html.contains("window.__pageSettings") {
        // The current tvp.info client loads its articles from the portal's own API.
        id = spa_video_id(http, &final_url, page_id).await;
    }
    let id = id.unwrap_or_else(|| page_id.to_string());
    let mut m = embed(http, &id).await?;
    m.description = meta(&html, &["og:description"]).or(m.description);
    if m.thumbnail.is_none() {
        m.thumbnail = meta(&html, &["og:image"]);
    }
    m.extractor = "tvp".into();
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vod(live: bool, id: &str) -> Option<Target> {
        Some(Target::VodVideo { live, id: id.into() })
    }

    #[test]
    fn urls() {
        assert_eq!(target("https://www.tvp.pl/sess/tvplayer.php?object_id=51247504&amp;autoplay=false"), Some(Target::Embed("51247504".into())));
        assert_eq!(target("https://tvp.info/sess/TVPlayer2/embed.php?ID=50595757"), Some(Target::Embed("50595757".into())));
        assert_eq!(target("https://wiadomosci.tvp.pl/sess/TVPlayer2/api.php?id=51233452"), Some(Target::Embed("51233452".into())));
        assert_eq!(
            target("https://www.tvp.pl/shared/details.php?copy_id=52205981&object_id=52204505&autoplay=false&is_muted=false"),
            Some(Target::Embed("52204505".into()))
        );
        assert_eq!(target("https://stream.tvp.pl/?channel_id=56969941"), Some(Target::Stream("56969941".into())));
        assert_eq!(target("https://tvpstream.vod.tvp.pl/?channel_id=1455"), Some(Target::Stream("1455".into())));
        assert_eq!(target("https://tvpstream.vod.tvp.pl/"), Some(Target::Stream("".into())));
        assert_eq!(target("https://vod.tvp.pl/dla-dzieci,24/laboratorium-alchemika-odcinki,309338/odcinek-24,S01E24,311357"), vod(false, "311357"));
        assert_eq!(target("https://vod.tvp.pl/filmy-dokumentalne,163/ukrainski-sluga-narodu,339667"), vod(false, "339667"));
        assert_eq!(target("https://vod.tvp.pl/live,1/tvp-world,399731"), vod(true, "399731"));
        assert_eq!(
            target("https://vod.tvp.pl/informacje-i-publicystyka,205/konskie-2025-debata-przedwyborcza-odcinki,2028435/odcinek--1,S01E-1,2028419"),
            vod(false, "2028419")
        );
        assert_eq!(target("https://vod.tvp.pl/seriale,18/ranczo-odcinki,316445"), Some(Target::VodSeries("316445".into())));
        assert_eq!(target("https://vod.tvp.pl/dla-dzieci,24/laboratorium-alchemika-odcinki,309338"), Some(Target::VodSeries("309338".into())));
        assert_eq!(target("https://swipeto.pl/64095316/uliczny-foxtrot-wypozyczalnia-kaset-kto-pamieta-dvdvideo"), Some(Target::Page("64095316".into())));
        assert_eq!(target("https://www.tvp.pl/polska-press-video-uploader/wideo/62042351"), Some(Target::Page("62042351".into())));
        assert_eq!(target("https://www.tvpparlament.pl/retransmisje-vod/inne/wizyta-premiera-mateusza-morawieckiego-w-firmie-berotu-sp-z-oo/48857277"), Some(Target::Page("48857277".into())));
        assert_eq!(target("https://tvpworld.com/48583640/tescos-polish-business-bought-by-danish-chain-netto"), Some(Target::Page("48583640".into())));
        assert_eq!(target("https://www.tvp.info/"), None);
        assert_eq!(target("https://example.com/48583640/x"), None);
    }

    #[test]
    fn player_answers() {
        let ok = "\"use strict\";\ncb({\n \"content\": {\"info\": {\"subtitle\": \"Razmova 091220\", \"isLive\": false, \"duration\": 876, \"ageGroup\": {\"minAge\": 1}},
            \"files\": [{\"type\":\"dash_h264\",\"url\":\"https://sdt.tvp.pl/v/video.ism/manifest\",\"protection\":null},
                {\"type\":\"hls\",\"url\":\"https://sdt.tvp.pl/v/video.ism/video.m3u8\",\"protection\":null},
                {\"type\":\"any_native\",\"url\":\"https://sdt.tvp.pl/v/video-4.mp4\",\"quality\":{\"bitrate\":1250000},\"protection\":null}]}});";
        let v = parse_jsonp(ok).unwrap();
        let (f, drm) = embed_formats(&v["content"]);
        assert!(!drm);
        assert_eq!(f.iter().map(|f| f.format_id.as_str()).collect::<Vec<_>>(), vec!["hls-1", "direct-2"]);
        assert_eq!(f[1].tbr, Some(1250.0));
        let paid = "\"use strict\";\ncb(null,[{\"code\":11,\"desc\":\"Obiekt wymaga płatności\"}]);";
        assert_eq!(parse_jsonp(paid).unwrap_err().code, "LOGIN_REQUIRED");
        let gone = "cb(null,[{\"desc\":\"Brak materiału\"}]);";
        assert_eq!(parse_jsonp(gone).unwrap_err().code, "VIDEO_UNAVAILABLE");
    }

    #[test]
    fn portal_pages() {
        assert_eq!(classic_video_id(r#"<iframe src="//www.tvp.pl/sess/TVPlayer2/embed.php?autoplay=1&ID=123456"></iframe>"#).as_deref(), Some("123456"));
        assert_eq!(classic_video_id("<script> tvpabc.video.init( 1, 4242 ) </script>").as_deref(), Some("4242"));
        let wd: Value = serde_json::from_str(r#"{"title":"Filmy","items":[{"_id":92890671,"type":"news","title":"W","url":"https://vod.tvp.pl/programy,88/wadowickie-odcinki,295157"},
            {"_id":5,"type":"video","title":"X"},{"_id":6,"type":"website","url":"https://jp2.tvp.pl/6/x"}],"items_total_count":3,"items_per_page":20}"#).unwrap();
        let e = vue_entries(&wd, "1");
        assert_eq!(e.len(), 3);
        assert_eq!(e[0].url, "https://vod.tvp.pl/programy,88/wadowickie-odcinki,295157");
        assert_eq!(e[1].url, "https://www.tvp.pl/sess/TVPlayer2/embed.php?ID=5");
        assert_eq!(e[2].url, "https://jp2.tvp.pl/6/x");
    }
}
