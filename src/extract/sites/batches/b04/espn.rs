//! ESPN:
//!
//! - Clips (`espn.com/video/clip/_/id/<n>`, `espn.go.com/video/clip?id=<n>`, `espnfc.com/.../video/<n>`, ...): ESPN's
//!   app API lists the clip's MP4 files and HLS playlists.
//! - Articles (any other `espn.com` page): the clip of the page's first play button.
//! - WatchESPN (`espn.com/watch/player/_/id/<uuid>`): free events through ESPN's media auth API; ESPN+ and
//!   TV-provider events answer `LOGIN_REQUIRED` (dx does no Disney or Adobe Pass sign-in).
//! - ESPNcricinfo videos (`espncricinfo.com/video/<slug>-<n>`): its consumer API's HLS and audio links.
//! - FiveThirtyEight features: the ABC News player they embed.

use crate::extract::util::{date_from_iso, date_from_unix, host, jnum, jstr, unix_from_iso, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

#[derive(Debug, PartialEq)]
enum Kind {
    Clip(String),
    Watch(String),
    Article,
    Cricinfo(String),
    FiveThirtyEight,
}

fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).unwrap())
}

fn kind(url: &str) -> Option<Kind> {
    static CLIP: OnceLock<Regex> = OnceLock::new();
    static WATCH: OnceLock<Regex> = OnceLock::new();
    static CRIC: OnceLock<Regex> = OnceLock::new();
    static ARTICLE: OnceLock<Regex> = OnceLock::new();
    static FTE: OnceLock<Regex> = OnceLock::new();
    let clip = re(
        &CLIP,
        r"^https?://(?:(?:(?:(?:\w+\.)+)?espn\.go|(?:www\.)?espn)\.com/(?:(?:video/(?:clip|iframe/twitter)|)(?:.*?\?.*?\bid=|/_/id/)|[^/]+/video/)|(?:www\.)espnfc\.(?:com|us)/(?:video/)?[^/]+/\d+/video/)(\d+)",
    );
    if let Some(c) = clip.captures(url) {
        return Some(Kind::Clip(c[1].to_string()));
    }
    let watch = re(&WATCH, r"^https?://(?:www\.)?espn\.com/(?:watch|espnplus)/player/_/id/([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})");
    if let Some(c) = watch.captures(url) {
        return Some(Kind::Watch(c[1].to_string()));
    }
    if let Some(c) = re(&CRIC, r"^https?://(?:www\.)?espncricinfo\.com/(?:cricket-)?videos?/[^#$&?/]+-(\d+)").captures(url) {
        return Some(Kind::Cricinfo(c[1].to_string()));
    }
    if re(&FTE, r"^https?://(?:www\.)?fivethirtyeight\.com/features/[^/?#]+").is_match(url) {
        return Some(Kind::FiveThirtyEight);
    }
    if re(&ARTICLE, r"^https?://(?:espn\.go|(?:www\.)?espn)\.com/(?:[^/]+/)*[^/?#]+").is_match(url) {
        return Some(Kind::Article);
    }
    None
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// Every media link under a clip's `links.source` / `links.mobile`, with its id (`HLS-HD`, `mezzanine`, ...).
fn walk_sources(v: &Value, base: Option<&str>, out: &mut Vec<(String, String)>) {
    let Some(m) = v.as_object() else { return };
    for (k, item) in m {
        if k == "alert" {
            continue;
        }
        match item {
            // A link takes the id of the object holding it (yt-dlp's naming).
            Value::String(u) => {
                if !out.iter().any(|(_, x)| x == u) {
                    out.push((base.unwrap_or("source").to_string(), u.clone()));
                }
            }
            Value::Object(_) => {
                let id = base.map(|b| format!("{b}-{k}")).unwrap_or_else(|| k.clone());
                walk_sources(item, Some(&id), out)
            }
            _ => {}
        }
    }
}

fn clip_formats(clip: &Value) -> Vec<Format> {
    let mut links = Vec::new();
    walk_sources(&clip["links"]["source"], None, &mut links);
    walk_sources(&clip["links"]["mobile"], None, &mut links);
    static Q: OnceLock<Regex> = OnceLock::new();
    let q = re(&Q, r"(\d+)p(\d+)_(\d+)k\.");
    let mut out: Vec<Format> = Vec::new();
    for (id, u) in links {
        // Auth endpoints answer JSON, not media; F4M and SMIL are Flash-era manifests.
        if !u.starts_with("http") || u.contains("watch.auth.api.espn.com") || out.iter().any(|f| f.url == u) {
            continue;
        }
        match url_ext(&u).as_deref() {
            Some("m3u8") => out.push(Format::hls(&id, &u)),
            Some("f4m" | "smil") => {}
            ext => {
                let mut f = Format::http(&id, &u, ext.unwrap_or("mp4"));
                if let Some(c) = q.captures(&u) {
                    f.height = c[1].parse().ok();
                    f.fps = c[2].parse().ok();
                    f.tbr = c[3].parse().ok();
                }
                if id == "mezzanine" {
                    f.preference = Some(1);
                }
                out.push(f);
            }
        }
    }
    out
}

fn clip_media(clip: &Value, id: &str) -> Result<Media> {
    let formats = clip_formats(clip);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("ESPN: this clip has no playable file"));
    }
    let ts = jstr(clip, &["originalPublishDate"]).and_then(|d| unix_from_iso(&d));
    let thumb = jstr(clip, &["thumbnail"]);
    Ok(Media {
        id: id.to_string(),
        title: jstr(clip, &["headline"]).unwrap_or_else(|| id.to_string()),
        extractor: "ESPN".into(),
        webpage_url: jstr(clip, &["links", "web", "href"]).unwrap_or_else(|| format!("https://www.espn.com/video/clip/_/id/{id}")),
        description: jstr(clip, &["caption"]).or_else(|| jstr(clip, &["description"])).map(|d| d.trim().to_string()).filter(|d| !d.is_empty()),
        duration: jnum(clip, &["duration"]).filter(|d| *d > 0.0),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), width: None, height: None }).collect(),
        thumbnail: thumb,
        formats,
        ..Default::default()
    })
}

async fn clip(http: &Http, id: &str) -> Result<Extracted> {
    let (status, d) = http.get_json_status(&format!("https://api-app.espn.com/v1/video/clips/{id}"), &[]).await?;
    let c = d.pointer("/videos/0").filter(|v| v.is_object()).ok_or_else(|| {
        if status == 404 {
            ExtractError::unavailable(format!("ESPN: clip {id} not found"))
        } else {
            ExtractError::unavailable(format!("ESPN: no clip {id} (HTTP {status})"))
        }
    })?;
    Ok(Extracted::Video(clip_media(c, id)?))
}

/// The clip id of an article's first play button.
fn article_clip(html: &str) -> Option<String> {
    static BTN: OnceLock<Regex> = OnceLock::new();
    static POP: OnceLock<Regex> = OnceLock::new();
    let btn = re(&BTN, r#"class=["'][^"']*video-play-button[^"']*["'][^>]+data-id=["'](\d+)"#);
    let pop = re(&POP, r#"class=["'][^"']*video-play-button[^"']*["'][^>]+data-popup-href=["'][^"']*/_/id/(\d+)"#);
    let a = btn.captures(html).map(|c| (c.get(0).unwrap().start(), c[1].to_string()));
    let b = pop.captures(html).map(|c| (c.get(0).unwrap().start(), c[1].to_string()));
    match (a, b) {
        (Some(a), Some(b)) => Some(if a.0 <= b.0 { a.1 } else { b.1 }),
        (a, b) => a.or(b).map(|x| x.1),
    }
}

async fn watch(http: &Http, id: &str, url: &str) -> Result<Extracted> {
    let d = http.get_json(&format!("https://watch-cdn.product.api.espn.com/api/product/v3/watchespn/web/playback/event?id={id}"), &[]).await?;
    let state = &d["playbackState"];
    let source = jstr(state, &["sourceId"]).unwrap_or_default();
    if source != "ESPN_FREE" {
        return Err(if source.contains("DTC") {
            ExtractError::login("WatchESPN: this event needs an ESPN+ subscription sign-in, which dx doesn't do")
        } else {
            ExtractError::login("WatchESPN: this event needs a TV provider sign-in, which dx doesn't do")
        });
    }
    let asset = http.get_json(&format!("https://watch.auth.api.espn.com/video/auth/media/{id}/asset?apikey=uiqlbgzdwuru14v627vdusswb"), &[]).await?;
    let stream = jstr(&asset, &["stream"]).filter(|s| s.starts_with("http")).ok_or_else(|| ExtractError::unavailable("WatchESPN: no stream for this event"))?;
    let thumb = jstr(state, &["posterHref"]);
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title: jstr(state, &["name"]).unwrap_or_else(|| id.to_string()),
        extractor: "WatchESPN".into(),
        webpage_url: url.to_string(),
        duration: jnum(&d, &["tracking", "duration"]),
        thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), width: None, height: None }).collect(),
        thumbnail: thumb,
        formats: vec![Format::hls("hls", &stream)],
        ..Default::default()
    }))
}

fn cricinfo_media(v: &Value, id: &str, url: &str) -> Result<Media> {
    let mut formats = Vec::new();
    for p in v["playbacks"].as_array().into_iter().flatten() {
        let Some(u) = jstr(p, &["url"]).filter(|u| u.starts_with("http")) else { continue };
        match jstr(p, &["type"]).as_deref() {
            Some("HLS") => formats.push(Format::hls("hls", &u)),
            Some("AUDIO") => {
                let ext = url_ext(&u).unwrap_or_else(|| "mp3".into());
                formats.push(Format::http("audio", &u, &ext).audio_only(if ext == "m4a" { "mp4a" } else { &ext }));
            }
            _ => {}
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("ESPNcricinfo: no stream for this video"));
    }
    let date = jstr(v, &["publishedAt"]).or_else(|| jstr(v, &["recordedAt"]));
    let ts = date.as_deref().and_then(unix_from_iso);
    Ok(Media {
        id: id.to_string(),
        title: jstr(v, &["title"]).unwrap_or_else(|| id.to_string()),
        extractor: "ESPNCricInfo".into(),
        webpage_url: url.to_string(),
        description: jstr(v, &["summary"]),
        duration: jnum(v, &["duration"]),
        timestamp: ts,
        upload_date: date.as_deref().and_then(date_from_iso),
        formats,
        ..Default::default()
    })
}

async fn cricinfo(http: &Http, id: &str, url: &str) -> Result<Extracted> {
    let api = format!("https://hs-consumer-api.espncricinfo.com/v1/pages/video/video-details?videoId={id}");
    let d = match http.get_json(&api, &[("Referer", "https://www.espncricinfo.com/")]).await {
        // Its CDN answers a bot check ("Access Denied") to many networks.
        Err(e) if e.code == "HTTP_FORBIDDEN" => return Err(ExtractError::blocked("ESPNcricinfo")),
        other => other?,
    };
    let v = d.get("video").filter(|v| v.is_object()).ok_or_else(|| ExtractError::unavailable("ESPNcricinfo: no such video"))?;
    Ok(Extracted::Video(cricinfo_media(v, id, url)?))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Clip(id) => clip(http, &id).await,
        Kind::Watch(id) => watch(http, &id, url).await,
        Kind::Cricinfo(id) => cricinfo(http, &id, url).await,
        Kind::Article => {
            // ESPN's CDN may answer an AWS WAF challenge (202, empty body) instead of the page.
            let mut rb = http.client().get(url).header("User-Agent", &http.user_agent).header("Accept-Language", "en-US,en;q=0.9");
            if let Some(c) = http.cookie_header(url) {
                rb = rb.header("Cookie", c);
            }
            let r = rb
                .send()
                .await
                .map_err(|e| ExtractError::new("NETWORK", format!("{url}: {e}")))?;
            if r.headers().contains_key("x-amzn-waf-action") {
                return Err(ExtractError::blocked("ESPN"));
            }
            if !r.status().is_success() {
                return Err(ExtractError::new(if r.status().as_u16() == 404 { "NOT_FOUND" } else { "HTTP_STATUS" }, format!("{url} answered {}", r.status())));
            }
            let html = r.text().await.map_err(|e| ExtractError::new("NETWORK", e.to_string()))?;
            let id = article_clip(&html).ok_or_else(|| ExtractError::unavailable("ESPN: no video on this page"))?;
            clip(http, &id).await
        }
        Kind::FiveThirtyEight => {
            let (_, html) = http.get_text(url, &[]).await?;
            static EMBED: OnceLock<Regex> = OnceLock::new();
            let e = re(&EMBED, r#"<iframe[^>]+src=["'](https?://fivethirtyeight\.abcnews\.go\.com/video/embed/\d+/\d+)"#);
            match e.captures(&html) {
                Some(c) => Ok(Extracted::Url { url: c[1].to_string() }),
                None => Err(ExtractError::unavailable(format!("FiveThirtyEight: no video on this page ({})", host(url)))),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_kinds() {
        let clip = |u: &str, id: &str| assert_eq!(kind(u), Some(Kind::Clip(id.into())), "{u}");
        clip("http://espn.go.com/video/clip?id=10365079", "10365079");
        clip("https://broadband.espn.go.com/video/clip?id=18910086", "18910086");
        clip("http://nonredline.sports.espn.go.com/video/clip?id=19744672", "19744672");
        clip("https://cdn.espn.go.com/video/clip/_/id/19771774", "19771774");
        clip("http://www.espn.com/video/clip?id=10365079", "10365079");
        clip("http://www.espn.com/video/clip/_/id/17989860", "17989860");
        clip("https://espn.go.com/video/iframe/twitter/?cms=espn&id=10365079", "10365079");
        clip("http://www.espnfc.us/video/espn-fc-tv/86/video/3319154/nashville-unveiled-as-the-newest-club-in-mls", "3319154");
        clip("http://www.espnfc.com/english-premier-league/23/video/3324163/premier-league-in-90-seconds-golden-tweets", "3324163");
        clip("http://www.espn.com/espnw/video/26066627/arkansas-gibson-completes-hr-cycle-four-innings", "26066627");
        clip("http://www.espn.com/watch/player?id=19141491", "19141491");
        clip("http://www.espn.com/watch/player?bucketId=257&id=19505875", "19505875");
        assert_eq!(kind("http://espn.go.com/nba/recap?gameId=400793786"), Some(Kind::Article));
        assert_eq!(kind("http://espn.go.com/sports/endurance/story/_/id/12893522/dzhokhar-tsarnaev"), Some(Kind::Article));
        assert_eq!(
            kind("https://www.espn.com/watch/player/_/id/11ce417a-6ac9-42b6-8a15-46aeb9ad5710"),
            Some(Kind::Watch("11ce417a-6ac9-42b6-8a15-46aeb9ad5710".into()))
        );
        assert_eq!(kind("https://www.espncricinfo.com/video/finch-chasing-comes-with-risks-despite-world-cup-trend-1289135"), Some(Kind::Cricinfo("1289135".into())));
        assert_eq!(
            kind("https://www.espncricinfo.com/cricket-videos/daryl-mitchell-mitchell-santner-is-one-of-the-best-white-ball-spinners-india-vs-new-zealand-1356225"),
            Some(Kind::Cricinfo("1356225".into()))
        );
        assert_eq!(kind("http://fivethirtyeight.com/features/how-the-6-8-raiders-can-still-make-the-playoffs/"), Some(Kind::FiveThirtyEight));
        assert_eq!(kind("https://www.espn.com/"), None);
        assert_eq!(kind("https://example.com/video/clip?id=1"), None);
    }

    #[test]
    fn clip_links_and_pages() {
        let c = serde_json::json!({"headline": "Mahomes", "duration": 81, "originalPublishDate": "2026-12-22T15:21:04Z", "links": {
            "source": {"href": "https://e/a.mp4", "HD": {"href": "https://e/a.mp4"}, "HLS": {"href": "https://c/p.m3u8", "cmaf": {"href": "https://c/c.m3u8"},
                "shield": {"href": "https://watch.auth.api.espn.com/video/auth/media/x/asset"}}, "mezzanine": {"href": "https://e/m_720p30_2896k.mp4"}},
            "mobile": {"href": "https://watch.auth.api.espn.com/x", "alert": {"href": "https://m.espn.com/a"}, "source": {"href": "https://e/a.mp4"}}}});
        let m = clip_media(&c, "50858313").unwrap();
        let ids: Vec<&str> = m.formats.iter().map(|f| f.format_id.as_str()).collect();
        assert!(ids.contains(&"HLS") && ids.contains(&"HLS-cmaf") && ids.contains(&"mezzanine"), "{ids:?}");
        assert_eq!(m.formats.len(), 4);
        let mez = m.formats.iter().find(|f| f.format_id == "mezzanine").unwrap();
        assert_eq!((mez.height, mez.tbr), (Some(720), Some(2896.0)));
        assert_eq!(m.upload_date.as_deref(), Some("20261222"));
        assert_eq!(article_clip(r#"<span class="video-play-button" data-id="50837997"><span class="video-play-button" data-id="1">"#).as_deref(), Some("50837997"));
        assert_eq!(
            article_clip(r#"<span class="video-play-button video-play-button--onefeed" data-popup-href="/video/clip/_/id/50858313/mahomes">"#).as_deref(),
            Some("50858313")
        );
        let v = serde_json::json!({"title": "Finch", "duration": 96, "publishedAt": "2021-11-13T10:00:00.000Z",
            "playbacks": [{"type": "HLS", "url": "https://h/a.m3u8"}, {"type": "AUDIO", "url": "https://h/a.mp3"}, {"type": "DASH", "url": "https://h/a.mpd"}]});
        let m = cricinfo_media(&v, "1289135", "u").unwrap();
        assert_eq!((m.formats.len(), m.upload_date.as_deref()), (2, Some("20211113")));
    }
}
