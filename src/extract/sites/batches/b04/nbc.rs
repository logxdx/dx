//! NBCUniversal's sites, all on ThePlatform (mpx):
//!
//! - NBC (`nbc.com/<show>/video/<slug>/<id>`): the page's `PRELOAD` state names the mpx guid and account.
//! - Bravo, Oxygen and SYFY (`bravotv.com/...`, `oxygen.com/...`, `syfy.com/<show>/.../videos/<slug>`): the page's
//!   Drupal settings (`ls_playlist`) or its `tve-video-deck-app` element name the release.
//! - NBC Olympics (`nbcolympics.com/videos/<slug>`): the page names a `link.theplatform.com` release.
//! - NBC and Telemundo stations (`nbcnewyork.com/...`, `telemundo52.com/...`): the page's `nbc` settings and
//!   `data-videos` name the player, whose SMIL lists the HLS link and MP4 file; station livestreams too.
//!
//! Full episodes behind a TV-provider sign-in answer `LOGIN_REQUIRED` (dx does no Adobe Pass sign-in); DRM-only
//! streams `DRM_PROTECTED`; outside the US, mpx answers `GeoLocationBlocked` for most of NBC's video (`GEO_BLOCKED`).

use super::theplatform::{self, nbcu_hls, parse_preview, smil, smil_formats};
use crate::extract::util::{date_from_unix, host, html_unescape, jnum, json_after, json_ld, jstr, meta, path_parts, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

const STATIONS: &[&str] = &[
    "nbcbayarea",
    "nbcboston",
    "nbcchicago",
    "nbcconnecticut",
    "nbcdfw",
    "nbclosangeles",
    "nbcmiami",
    "nbcnewyork",
    "nbcphiladelphia",
    "nbcsandiego",
    "nbcwashington",
    "necn",
    "telemundo52",
    "telemundoarizona",
    "telemundochicago",
    "telemundonuevainglaterra",
];

#[derive(Debug, PartialEq)]
enum Site {
    Nbc,
    /// Bravo, Oxygen, SYFY.
    Nbcu,
    Olympics,
    /// A station, by its domain name (`nbcboston`).
    Station(String),
}

fn site(url: &str) -> Option<Site> {
    let h = host(url);
    let p = path_parts(url);
    static NBC: OnceLock<Regex> = OnceLock::new();
    static SYFY: OnceLock<Regex> = OnceLock::new();
    match h.as_str() {
        "nbc.com" => NBC
            .get_or_init(|| Regex::new(r"^https?://(?:www\.)?nbc\.com/(?:classic-tv/)?[^/?#]+/video/[^/?#]+/\w+").unwrap())
            .is_match(url)
            .then_some(Site::Nbc),
        "bravotv.com" | "oxygen.com" if p.len() >= 2 => Some(Site::Nbcu),
        "syfy.com" => SYFY
            .get_or_init(|| Regex::new(r"^https?://(?:www\.)?syfy\.com/[^/?#]+/(?:season-\d+/episode-\d+/(?:videos/)?|videos/)[^/?#]+").unwrap())
            .is_match(url)
            .then_some(Site::Nbcu),
        "nbcolympics.com" if p.len() >= 2 && matches!(p[0].as_str(), "video" | "videos") => Some(Site::Olympics),
        _ => {
            let name = h.strip_suffix(".com")?;
            (STATIONS.contains(&name) && !p.is_empty()).then(|| Site::Station(name.to_string()))
        }
    }
}

pub fn matches(url: &str) -> bool {
    site(url).is_some()
}

fn thumbs(t: &Option<String>) -> Vec<Thumbnail> {
    t.iter().map(|u| Thumbnail { url: u.clone(), width: None, height: None }).collect()
}

/// The video object in nbc.com's `PRELOAD` state: the one with an mpx guid and account.
fn nbc_video_data(state: &Value) -> Option<Value> {
    fn walk(v: &Value) -> Option<Value> {
        match v {
            Value::Object(m) => {
                if m.get("mpxGuid").and_then(Value::as_str).is_some() && m.get("mpxAccountId").and_then(Value::as_str).is_some() {
                    return Some(v.clone());
                }
                m.values().find_map(walk)
            }
            Value::Array(a) => a.iter().find_map(walk),
            _ => None,
        }
    }
    walk(&state["pages"]).or_else(|| walk(state))
}

async fn nbc(http: &Http, url: &str) -> Result<Extracted> {
    let (page_url, html) = http.get_text(url, &[]).await?;
    let state = json_after(&html, "PRELOAD=").or_else(|| json_after(&html, "PRELOAD =")).unwrap_or(Value::Null);
    let data = nbc_video_data(&state).ok_or_else(|| ExtractError::unavailable("NBC: no video on this page"))?;
    let guid = jstr(&data, &["mpxGuid"]).unwrap_or_default();
    let path = format!("NnzsPC/media/guid/{}/{guid}", jstr(&data, &["mpxAccountId"]).unwrap_or_default());
    if data["locked"].as_bool() == Some(true) {
        return Err(ExtractError::login("NBC: this video needs a TV provider sign-in, which dx doesn't do"));
    }
    let (hls, _) = nbcu_hls(http, "NBC", &path, "").await?;
    let p = parse_preview(&theplatform::preview(http, &path).await);
    let thumb = p.thumbnails.first().map(|t| t.url.clone());
    let mut tags = p.tags.clone();
    for k in data["keywords"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        if !tags.iter().any(|t| t == k) {
            tags.push(k.to_string());
        }
    }
    Ok(Extracted::Video(Media {
        title: p.title.or_else(|| jstr(&data, &["secondaryTitle"])).unwrap_or_else(|| guid.clone()),
        id: guid,
        extractor: "NBC".into(),
        webpage_url: page_url,
        description: p.description.or_else(|| jstr(&data, &["description"])),
        duration: p.duration,
        timestamp: p.timestamp,
        upload_date: p.timestamp.map(date_from_unix),
        uploader: p.uploader,
        channel: jstr(&data, &["seriesShortTitle"]),
        tags,
        thumbnails: p.thumbnails,
        thumbnail: thumb,
        subtitles: p.subtitles,
        formats: vec![Format::hls("hls", &hls)],
        ..Default::default()
    }))
}

/// The attributes of the page's first element with class `class`.
fn element_attrs(html: &str, class: &str) -> Option<std::collections::BTreeMap<String, String>> {
    let re = Regex::new(&format!(r#"<[a-zA-Z]+[^>]*\bclass="[^"]*\b{}\b[^"]*"[^>]*>"#, regex::escape(class))).ok()?;
    let tag = re.find(html)?.as_str();
    static ATTR: OnceLock<Regex> = OnceLock::new();
    let attr = ATTR.get_or_init(|| Regex::new(r#"([a-zA-Z][\w-]*)="([^"]*)""#).unwrap());
    Some(attr.captures_iter(tag).map(|c| (c[1].to_string(), html_unescape(&c[2]))).collect())
}

/// The release of a Bravo, Oxygen or SYFY page: (mpx account pid, account id, guid, metadata, needs sign-in).
fn nbcu_release(html: &str, settings: &Value) -> Option<(String, String, String, Value, bool)> {
    if let Some(a) = element_attrs(html, "tve-video-deck-app") {
        let pid = a.get("data-mpx-media-account-pid").or_else(|| a.get("data-mpx-account-pid"))?.clone();
        let acct = a.get("data-mpx-media-account-id")?.clone();
        let meta: Value = a.get("data-normalized-video").and_then(|j| serde_json::from_str(j).ok()).unwrap_or(Value::Null);
        let guid = a.get("data-guid").cloned().or_else(|| jstr(&meta, &["guid"]))?;
        let mut meta = meta;
        if meta.is_null() {
            meta = serde_json::json!({
                "title": a.get("data-title"), "description": a.get("data-description"),
                "durationInSeconds": a.get("data-duration-in-seconds").and_then(|d| d.parse::<f64>().ok()),
                "thumbnailUrl": a.get("data-thumbnail-url"),
            });
        }
        return Some((pid, acct, guid, meta, a.get("data-entitlement").map(String::as_str) == Some("auth")));
    }
    let pl = settings["ls_playlist"].as_object()?.values().find(|v| v["defaultGuid"].is_string())?;
    let guid = jstr(pl, &["defaultGuid"])?;
    let pid = jstr(pl, &["mpxMediaAccountPid"]).or_else(|| jstr(pl, &["mpxAccountPid"]))?;
    let acct = jstr(pl, &["mpxMediaAccountId"])?;
    let meta = pl["videos"].as_array().into_iter().flatten().find(|v| jstr(v, &["guid"]).as_deref() == Some(&guid)).cloned().unwrap_or(Value::Null);
    Some((pid, acct, guid, meta, false))
}

async fn nbcu(http: &Http, url: &str) -> Result<Extracted> {
    let (page_url, html) = http.get_text(url, &[]).await?;
    static SETTINGS: OnceLock<Regex> = OnceLock::new();
    let marker = SETTINGS.get_or_init(|| Regex::new(r#"<script[^>]+data-drupal-selector="drupal-settings-json"[^>]*>"#).unwrap());
    let settings = crate::extract::util::json_after_re(&html, marker).unwrap_or(Value::Null);
    let (pid, acct, guid, md, auth) = nbcu_release(&html, &settings).ok_or_else(|| ExtractError::unavailable("NBCUniversal: no video on this page"))?;
    let site_name = match host(&page_url).as_str() {
        "syfy.com" => "SYFY",
        "oxygen.com" => "Oxygen",
        _ => "Bravo",
    };
    if auth {
        return Err(ExtractError::login(format!("{site_name}: this episode needs a TV provider sign-in, which dx doesn't do")));
    }
    let path = format!("{pid}/media/guid/{acct}/{guid}");
    let (hls, _) = nbcu_hls(http, site_name, &path, "").await?;
    let p = parse_preview(&theplatform::preview(http, &path).await);
    let ts = jstr(&md, &["airDate"]).and_then(|d| unix_from_iso(&d)).or(p.timestamp);
    let thumb = jstr(&md, &["thumbnailUrl"]).or_else(|| p.thumbnails.first().map(|t| t.url.clone()));
    Ok(Extracted::Video(Media {
        title: jstr(&md, &["title"]).or(p.title).unwrap_or_else(|| guid.clone()),
        id: guid,
        extractor: site_name.to_string(),
        webpage_url: page_url,
        description: jstr(&md, &["description"]).or(p.description),
        duration: jnum(&md, &["durationInSeconds"]).or(p.duration),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        uploader: p.uploader,
        channel: jstr(&md, &["show"]),
        tags: p.tags,
        thumbnails: thumbs(&thumb),
        thumbnail: thumb,
        subtitles: p.subtitles,
        formats: vec![Format::hls("hls", &hls)],
        ..Default::default()
    }))
}

/// The `link.theplatform.com` release an NBC Olympics page plays.
fn olympics_release(html: &str) -> Option<String> {
    static EMBED: OnceLock<Regex> = OnceLock::new();
    let re = EMBED.get_or_init(|| Regex::new(r#"["']embedUrl["']\s*:\s*["'](https?://(?:link|player)\.theplatform\.com/[^"']+)["']"#).unwrap());
    if let Some(c) = re.captures(html) {
        return Some(c[1].replace("\\/", "/"));
    }
    let settings = json_after(html, "jQuery.extend(Drupal.settings,")?;
    jstr(&settings, &["vod", "iframe_url"]).map(|u| u.replace("vplayer.nbcolympics.com", "player.theplatform.com"))
}

async fn olympics(http: &Http, url: &str) -> Result<Extracted> {
    let (page_url, html) = http.get_text(url, &[]).await?;
    let release = olympics_release(&html).ok_or_else(|| ExtractError::unavailable("NBC Olympics: no video on this page"))?;
    let Some(path) = release.split_once("link.theplatform.com/s/").map(|(_, p)| p.split(['?', '#']).next().unwrap_or(p).to_string()) else {
        // A player page: yt-dlp's ThePlatform extractor reads those.
        return Ok(Extracted::Url { url: release });
    };
    let s = smil(http, &path, "mbr=true&formats=MPEG4%2CM3U&manifest=m3u").await?;
    let formats = smil_formats(&s);
    if formats.is_empty() {
        return Err(match &s.exception {
            Some((e, t)) => theplatform::exception_error("NBC Olympics", e, t),
            None => ExtractError::unavailable("NBC Olympics: no stream for this video"),
        });
    }
    let p = parse_preview(&theplatform::preview(http, &path).await);
    let id = path.rsplit('/').next().unwrap_or(&path).to_string();
    let thumb = p.thumbnails.first().map(|t| t.url.clone()).or_else(|| meta(&html, &["og:image"]));
    Ok(Extracted::Video(Media {
        title: p.title.or_else(|| meta(&html, &["og:title"])).unwrap_or_else(|| id.clone()),
        id,
        extractor: "nbcolympics".into(),
        webpage_url: page_url,
        description: p.description,
        duration: p.duration.or_else(|| s.videos.iter().find_map(|v| v.dur_ms).map(|d| d / 1000.0)),
        timestamp: p.timestamp,
        upload_date: p.timestamp.map(date_from_unix),
        uploader: p.uploader,
        thumbnails: thumbs(&thumb),
        thumbnail: thumb,
        subtitles: p.subtitles,
        formats,
        ..Default::default()
    }))
}

/// A station page's `data-videos` (first entry) merged with its `data-meta`.
fn station_video_data(html: &str) -> Value {
    static VIDEOS: OnceLock<Regex> = OnceLock::new();
    static META: OnceLock<Regex> = OnceLock::new();
    let mut out = serde_json::Map::new();
    if let Some(c) = VIDEOS.get_or_init(|| Regex::new(r#"data-videos="(\[[^"]*)""#).unwrap()).captures(html) {
        if let Ok(Value::Array(a)) = serde_json::from_str::<Value>(&html_unescape(&c[1])) {
            if let Some(Value::Object(m)) = a.into_iter().next() {
                out.extend(m);
            }
        }
    }
    if let Some(c) = META.get_or_init(|| Regex::new(r#"data-meta="(\{[^"]*)""#).unwrap()).captures(html) {
        if let Ok(Value::Object(m)) = serde_json::from_str::<Value>(&html_unescape(&c[1])) {
            out.extend(m);
        }
    }
    Value::Object(out)
}

/// A key of the station's video data, or of its `video.meta` object.
fn station_field(v: &Value, keys: &[&str]) -> Option<String> {
    for k in keys {
        for base in [v, &v["video"]["meta"], &v["video"], &v["meta"]] {
            if let Some(s) = base.get(*k).and_then(|x| x.as_str().map(str::to_string).or_else(|| x.as_u64().map(|n| n.to_string()))).filter(|s| !s.is_empty()) {
                return Some(s);
            }
        }
    }
    None
}

async fn station(http: &Http, url: &str, channel: &str) -> Result<Extracted> {
    let (page_url, html) = http.get_text(url, &[]).await?;
    let nbc = json_after(&html, "Object.assign(nbc,").or_else(|| json_after(&html, "var nbc =")).unwrap_or(Value::Null);
    let pdk = jstr(&nbc, &["pdkAcct"]).unwrap_or_else(|| "Yh1nAC".into());
    let fw_ssid = jstr(&nbc, &["video", "fwSSID"]);
    let data = station_video_data(&html);
    if data.as_object().is_none_or(|m| m.is_empty()) {
        return Err(ExtractError::unavailable(format!("{channel}: no video on this page")));
    }
    let id = path_parts(&page_url).last().cloned().unwrap_or_else(|| channel.to_string());
    let live = station_field(&data, &["mpx_is_livestream"]).as_deref() == Some("1");
    let player = if live {
        station_field(&data, &["mpx_m3upid", "mpx_pid", "pid_streaming_web_medium"])
    } else {
        station_field(&data, &["pid_streaming_web_high", "mpx_pid"])
    };
    let mut formats = Vec::new();
    if !live {
        if let Some(u) = station_field(&data, &["mp4_url"]).filter(|u| u.starts_with("http")) {
            let mut f = Format::http("http-mp4", &u, "mp4");
            static H: OnceLock<Regex> = OnceLock::new();
            f.height = H.get_or_init(|| Regex::new(r"\d+-(\d+)p").unwrap()).captures(u.rsplit('/').next().unwrap_or("")).and_then(|c| c[1].parse().ok());
            f.width = f.height.and_then(|h| match h {
                1080 => Some(1920),
                720 => Some(1280),
                540 => Some(960),
                360 => Some(640),
                234 => Some(416),
                _ => None,
            });
            formats.push(f);
        }
    }
    let mut duration = None;
    let mut subtitles = std::collections::BTreeMap::new();
    if let (Some(player), Some(ssid)) = (player, fw_ssid) {
        let net = jstr(&nbc, &["video", "fwNetworkID"]).unwrap_or_else(|| "382114".into());
        let query = format!(
            "formats=MPEG-DASH%20none,M3U%20none,MPEG-DASH%20none,MPEG4,MP3&fwsitesection={}&fwNetworkID={net}&pprofile=ots_desktop_html&sensitive=false&w=1920&h=1080&mode={}&vpaid=script&schema=2.0&sdk=PDK%206.1.3",
            crate::extract::util::enc(&ssid),
            if live { "LIVE" } else { "on-demand" }
        );
        match smil(http, &format!("{pdk}/{player}"), &query).await {
            Ok(s) => {
                duration = s.videos.iter().find_map(|v| v.dur_ms).map(|d| d / 1000.0);
                for f in smil_formats(&s) {
                    if !formats.iter().any(|x: &Format| x.url == f.url) {
                        formats.push(f);
                    }
                }
                for (lang, src) in s.subtitles {
                    let ext = crate::extract::util::url_ext(&src).unwrap_or_else(|| "ttml".into());
                    subtitles.entry(lang).or_insert_with(Vec::new).push(crate::extract::Subtitle { url: src, ext, name: None });
                }
                if formats.is_empty() {
                    if let Some((e, t)) = &s.exception {
                        return Err(theplatform::exception_error(channel, e, t));
                    }
                }
            }
            Err(e) if live => return Err(e),
            Err(_) => {}
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable(format!("{channel}: no video content found on this page")));
    }
    let date = station_field(&data, &["date_string", "date_gmt"])
        .and_then(|d| {
            static DT: OnceLock<Regex> = OnceLock::new();
            DT.get_or_init(|| Regex::new(r#"datetime="([^"]+)""#).unwrap()).captures(&d).map(|c| c[1].to_string()).or(Some(d))
        })
        .or_else(|| ["prop70", "eVar70", "eVar59"].iter().find_map(|k| jstr(&nbc, &["dataLayer", "adobe", k])));
    let ts = if live { None } else { date.and_then(|d| unix_from_iso(&d)) };
    let title = if live {
        format!("{channel} livestream")
    } else {
        station_field(&data, &["title"])
            .or_else(|| jstr(&nbc, &["dataLayer", "contenttitle"]))
            .or_else(|| jstr(&nbc, &["dataLayer", "adobe", "prop22"]))
            .or_else(|| jstr(&nbc, &["dataLayer", "contentTitle"]))
            .or_else(|| meta(&html, &["og:title"]))
            .unwrap_or_else(|| id.clone())
    };
    let description = station_field(&data, &["summary", "excerpt", "video_hero_text"]).map(|d| strip_tags(&d)).filter(|d| !d.is_empty());
    let thumb = meta(&html, &["og:image"]).or_else(|| json_ld(&html).iter().find_map(|v| jstr(v, &["thumbnailUrl"])));
    Ok(Extracted::Video(Media {
        id,
        title,
        extractor: "NBCStations".into(),
        webpage_url: page_url,
        description,
        duration,
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        channel: Some(channel.to_string()),
        channel_id: jstr(&nbc, &["callLetters"]),
        uploader: jstr(&nbc, &["on_air_name"]).filter(|s| !s.is_empty()),
        is_live: live.then_some(true),
        thumbnails: thumbs(&thumb),
        thumbnail: thumb,
        subtitles,
        formats,
        ..Default::default()
    }))
}

fn strip_tags(s: &str) -> String {
    static TAG: OnceLock<Regex> = OnceLock::new();
    html_unescape(&TAG.get_or_init(|| Regex::new(r"<[^>]+>").unwrap()).replace_all(s, "")).trim().to_string()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match site(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Site::Nbc => nbc(http, url).await,
        Site::Nbcu => nbcu(http, url).await,
        Site::Olympics => olympics(http, url).await,
        Site::Station(ch) => station(http, url, &ch).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(site("http://www.nbc.com/the-tonight-show/video/jimmy-fallon-surprises-fans-at-ben-jerrys/2848237"), Some(Site::Nbc));
        assert_eq!(site("https://www.nbc.com/classic-tv/charles-in-charge/video/charles-in-charge-pilot/n3310"), Some(Site::Nbc));
        assert_eq!(site("https://www.nbc.com/up-all-night/video/day-after-valentine%27s-day/n2189"), Some(Site::Nbc));
        assert_eq!(site("https://www.nbc.com/the-tonight-show"), None);
        assert_eq!(site("https://www.bravotv.com/top-chef/season-16/episode-15/videos/the-top-chef-season-16-winner-is"), Some(Site::Nbcu));
        assert_eq!(site("https://www.oxygen.com/in-ice-cold-blood/season-1/closing-night"), Some(Site::Nbcu));
        assert_eq!(site("https://www.syfy.com/face-off/season-13/episode-10/videos/keyed-up"), Some(Site::Nbcu));
        assert_eq!(site("https://www.syfy.com/face-off"), None);
        assert_eq!(site("https://www.nbcolympics.com/videos/watch-final-minutes-team-usas-mens-basketball-gold"), Some(Site::Olympics));
        assert_eq!(site("http://www.nbcolympics.com/video/justin-roses-son-leo-was-tears-after-his-dad-won-gold"), Some(Site::Olympics));
        assert_eq!(
            site("https://www.nbcboston.com/weather/video-weather/highs-near-freezing-in-boston-on-wednesday/2961135/"),
            Some(Site::Station("nbcboston".into()))
        );
        assert_eq!(site("https://www.telemundoarizona.com/responde/x/2247002/"), Some(Site::Station("telemundoarizona".into())));
        assert_eq!(site("https://www.nbcnews.com/news/x"), None);
    }

    #[test]
    fn page_data() {
        let state = serde_json::json!({"pages": {"/x/video/y/2848237": {"base": {"metadata": {"mpxGuid": "2848237", "mpxAccountId": "2410887629", "locked": false}}}}});
        assert_eq!(nbc_video_data(&state).unwrap()["mpxAccountId"], "2410887629");
        let html = r#"<div class="tve-video-deck-app" data-title="Closing Night" data-entitlement="auth" data-mpx-account-pid="aP01lAnLliTO"
            data-mpx-media-account-id="2710123401" data-guid="3692045" data-duration-in-seconds="2629"></div>"#;
        let (pid, acct, guid, md, auth) = nbcu_release(html, &Value::Null).unwrap();
        assert_eq!((pid.as_str(), acct.as_str(), guid.as_str(), auth), ("aP01lAnLliTO", "2710123401", "3692045", true));
        assert_eq!(md["durationInSeconds"], 2629.0);
        let settings = serde_json::json!({"ls_playlist": {"k": {"defaultGuid": "3774403", "mpxAccountPid": "aP01lAnLliTO", "mpxMediaAccountId": "2710123402",
            "videos": [{"guid": "1", "title": "No"}, {"guid": "3774403", "title": "Keyed Up"}]}}});
        let (_, _, guid, md, auth) = nbcu_release("", &settings).unwrap();
        assert_eq!((guid.as_str(), md["title"].as_str(), auth), ("3774403", Some("Keyed Up"), false));
        assert_eq!(
            olympics_release(r#"{"embedUrl": "http://link.theplatform.com/s/BxmELC/media/SAwGfPlQ1q01"}"#).as_deref(),
            Some("http://link.theplatform.com/s/BxmELC/media/SAwGfPlQ1q01")
        );
        let st = r#"<div data-videos="[{&quot;title&quot;:&quot;Highs&quot;,&quot;mp4_url&quot;:&quot;https:\/\/a\/x-1080p.mp4&quot;,&quot;video&quot;:{&quot;meta&quot;:{&quot;mpx_pid&quot;:&quot;abc&quot;}}}]" data-meta="{&quot;mpx_is_livestream&quot;:&quot;0&quot;}"></div>"#;
        let d = station_video_data(st);
        assert_eq!(station_field(&d, &["title"]).as_deref(), Some("Highs"));
        assert_eq!(station_field(&d, &["mp4_url"]).as_deref(), Some("https://a/x-1080p.mp4"));
        assert_eq!(station_field(&d, &["pid_streaming_web_high", "mpx_pid"]).as_deref(), Some("abc"));
        assert_eq!(station_field(&d, &["mpx_is_livestream"]).as_deref(), Some("0"));
        assert_eq!(strip_tags("<p>Today &amp; tomorrow</p>"), "Today & tomorrow");
    }
}
