//! Facebook public videos and reels (`facebook.com/<page>/videos/<id>`, `/watch/?v=<id>`, `/reel/<id>`,
//! `/video.php?v=<id>`, `/share/v/...`, `fb.watch/...`), read from the page as a logged-out browser sees it: the
//! progressive SD and HD files the web player uses, or the embed player's. Videos Facebook shows only to signed-in
//! viewers answer LOGIN_REQUIRED (pass `--cookies`).

use crate::extract::util::{date_from_unix, enc, host, html_title, json_at, jstr, meta, path_parts, query_param, title_from_text};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use regex::Regex;
use std::sync::OnceLock;

const ACCEPT: (&str, &str) = ("Accept", "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8");

const ONION: &str = "facebookwkhpilnemxj7asaniu7vnjjbiltxjqhye3mhbshg7kx5tfyd.onion";
const AD_VIDEO: &str = "#dx-video=";

#[derive(Debug, PartialEq)]
enum Kind {
    /// A video, reel or post page.
    Page,
    /// `plugins/video.php?href=<link>`: the embedded link.
    Plugin(String),
    /// `flx/warn/?u=<link>`: the outside link Facebook warns about.
    Redirect(String),
    /// An Ad Library entry (`ads/library/?id=<id>`), and which of its videos.
    Ad(String, Option<usize>),
}

fn fb_host(url: &str) -> bool {
    let h = url::Url::parse(url).ok().and_then(|u| u.host_str().map(str::to_ascii_lowercase)).unwrap_or_default();
    h == "facebook.com" || h.ends_with(".facebook.com") || h == ONION || h.ends_with(&format!(".{ONION}"))
}

fn kind(url: &str) -> Option<Kind> {
    if let Some(id) = url.strip_prefix("facebook:") {
        return (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())).then_some(Kind::Page);
    }
    if host(url) == "fb.watch" {
        return (path_parts(url).len() == 1).then_some(Kind::Page);
    }
    if !fb_host(url) {
        return None;
    }
    let p = path_parts(url);
    let p: Vec<&str> = p.iter().map(String::as_str).collect();
    let q = |k: &str| query_param(url, k).filter(|v| !v.is_empty());
    let post_id = |s: &str| !s.is_empty() && (s.bytes().all(|b| b.is_ascii_digit()) || s.starts_with("pfbid") && s.bytes().all(|b| b.is_ascii_alphanumeric()));
    match p.as_slice() {
        ["plugins", "video.php"] => return q("href").filter(|h| h.starts_with("https")).map(Kind::Plugin),
        ["flx", "warn", ..] => return Some(Kind::Redirect(q("u").unwrap_or_default())),
        ["ads", "library"] => {
            let id = q("id").filter(|i| i.bytes().all(|b| b.is_ascii_digit()))?;
            let n = url.split_once(AD_VIDEO).and_then(|(_, n)| n.parse().ok());
            return Some(Kind::Ad(id, n));
        }
        ["share", "v" | "r", ..] => return Some(Kind::Page),
        ["permalink.php" | "photo.php" | "video.php" | "story.php"] | ["video", "video.php" | "embed"] | ["watch"] | ["watch", "live"] => {
            return ["v", "video_id", "story_fbid"].iter().filter_map(|k| q(k)).any(|v| post_id(&v)).then_some(Kind::Page);
        }
        [_, "posts", id, ..] | ["watchparty", id, ..] if post_id(id) => return Some(Kind::Page),
        ["events", rest @ ..] if rest.iter().take(2).any(|s| post_id(s)) => return Some(Kind::Page),
        ["groups", _, "permalink" | "posts", rest @ ..] if rest.iter().take(2).any(|s| post_id(s)) => return Some(Kind::Page),
        _ => {}
    }
    video_id(url).map(|_| Kind::Page)
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// The numeric video id a link names, if it names one directly.
fn video_id(url: &str) -> Option<String> {
    let num = |s: &str| (s.len() >= 6 && s.chars().all(|c| c.is_ascii_digit())).then(|| s.to_string());
    let p = path_parts(url);
    if let Some(v) = query_param(url, "v").filter(|_| p.first().is_some_and(|s| s == "watch" || s == "video.php")) {
        return num(&v);
    }
    if let Some(i) = p.iter().position(|s| s == "videos" || s == "reel" || s == "reels") {
        // `/<page>/videos/<slug>/<id>/` or `/<page>/videos/<id>/`.
        return p[i + 1..].iter().rev().find_map(|s| num(s));
    }
    None
}

fn json_string(raw: &str) -> Option<String> {
    serde_json::from_str::<String>(&format!("\"{raw}\"")).ok().filter(|s| s.starts_with("http"))
}

/// (SD, HD) links of video `id` (or the first video) in the page's Relay data.
fn native_urls(html: &str, id: Option<&str>) -> (Option<String>, Option<String>) {
    let marker = "\"videoDeliveryLegacyFields\":";
    let mut first = None;
    let mut from = 0;
    while let Some(i) = html[from..].find(marker) {
        let at = from + i + marker.len();
        from = at;
        let Some(v) = json_at(html, at) else { continue };
        let pair = (jstr(&v, &["browser_native_sd_url"]), jstr(&v, &["browser_native_hd_url"]));
        if pair.0.is_none() && pair.1.is_none() {
            continue;
        }
        if id.is_none() || jstr(&v, &["id"]).as_deref() == id {
            return pair;
        }
        first.get_or_insert(pair);
    }
    if let Some(p) = first {
        return p;
    }
    // The embed player's page.
    static SD: OnceLock<Regex> = OnceLock::new();
    static HD: OnceLock<Regex> = OnceLock::new();
    let sd = SD.get_or_init(|| Regex::new(r#""sd_src(?:_no_ratelimit)?":"([^"]+)""#).unwrap());
    let hd = HD.get_or_init(|| Regex::new(r#""hd_src(?:_no_ratelimit)?":"([^"]+)""#).unwrap());
    (sd.captures(html).and_then(|c| json_string(&c[1])), hd.captures(html).and_then(|c| json_string(&c[1])))
}

fn number_after(html: &str, key: &str) -> Option<f64> {
    let i = html.find(key)? + key.len();
    let rest = &html[i..];
    let end = rest.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(rest.len());
    rest[..end].parse().ok()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Page => {}
        Kind::Plugin(href) => return Ok(Extracted::Url { url: href }),
        Kind::Redirect(u) if u.starts_with("http") => return Ok(Extracted::Url { url: u }),
        Kind::Redirect(_) => return Err(ExtractError::parse("Facebook redirect link without its target")),
        Kind::Ad(id, n) => return ad(http, url, &id, n).await,
    }
    let url = &match url.strip_prefix("facebook:") {
        Some(id) => format!("https://www.facebook.com/video.php?v={id}"),
        None => url.to_string(),
    };
    let mut page = url.replacen("://m.facebook.com", "://www.facebook.com", 1).replacen("://web.facebook.com", "://www.facebook.com", 1);
    if host(&page) == "facebook.com" && !page.contains("://www.") {
        page = page.replacen("://facebook.com", "://www.facebook.com", 1);
    }
    let (final_url, html) = http.get_text(&page, &[ACCEPT, ("Sec-Fetch-Mode", "navigate")]).await?;
    if final_url.contains("/login") || final_url.contains("/checkpoint/") {
        return Err(ExtractError::login("Facebook shows this video only to signed-in viewers (pass --cookies)"));
    }
    let og_url = meta(&html, &["og:url"]).unwrap_or_default();
    let id = video_id(&final_url).or_else(|| video_id(&og_url)).or_else(|| video_id(url));
    let (mut sd, mut hd) = native_urls(&html, id.as_deref());
    if sd.is_none() && hd.is_none() {
        let plugin = format!("https://www.facebook.com/plugins/video.php?href={}", enc(&final_url));
        if let Ok((_, embed)) = http.get_text(&plugin, &[ACCEPT]).await {
            (sd, hd) = native_urls(&embed, id.as_deref());
        }
    }
    if sd.is_none() && hd.is_none() {
        if html.contains("login_form") || html.contains("/login/?next") && id.is_none() {
            return Err(ExtractError::login("Facebook shows this video only to signed-in viewers (pass --cookies)"));
        }
        return Err(ExtractError::unavailable("Facebook: no video found (private, removed, or only for signed-in viewers: try --cookies)"));
    }
    let mut formats = Vec::new();
    if let Some(u) = sd {
        let mut f = Format::http("sd", &u, "mp4");
        f.preference = Some(-1);
        formats.push(f);
    }
    if let Some(u) = hd {
        formats.push(Format::http("hd", &u, "mp4"));
    }
    let id = id.unwrap_or_else(|| "video".into());
    let desc = meta(&html, &["og:description", "description"]);
    // og:title reads "2.8M views · 1.3K reactions | <title> | Facebook".
    let og_title = meta(&html, &["og:title"]).or_else(|| html_title(&html)).map(|t| {
        let parts: Vec<&str> = t.split(" | ").collect();
        let parts: Vec<&str> = parts.into_iter().filter(|p| *p != "Facebook" && !p.contains(" views")).collect();
        parts.join(" | ")
    });
    let title = desc
        .as_deref()
        .and_then(|d| title_from_text(d, 100))
        .or(og_title.filter(|t| !t.is_empty()))
        .unwrap_or_else(|| format!("Facebook video {id}"));
    static OWNER: OnceLock<Regex> = OnceLock::new();
    let owner = OWNER
        .get_or_init(|| Regex::new(r#""owner":\{"__typename":"(?:User|Page)","name":"([^"]+)""#).unwrap())
        .captures(&html)
        .and_then(|c| serde_json::from_str::<String>(&format!("\"{}\"", &c[1])).ok());
    let ts = number_after(&html, "\"publish_time\":").map(|t| t as i64);
    let duration = number_after(&html, "\"length_in_second\":").or_else(|| {
        static D: OnceLock<Regex> = OnceLock::new();
        D.get_or_init(|| Regex::new(r#""playable_duration_in_ms":(\d+)"#).unwrap()).captures(&html).and_then(|c| c[1].parse::<f64>().ok()).map(|ms| ms / 1000.0)
    });
    let thumb = meta(&html, &["og:image"]);
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title,
        extractor: "facebook".into(),
        webpage_url: if og_url.starts_with("http") { og_url } else { final_url },
        description: desc,
        uploader: owner,
        duration,
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnail: thumb,
        formats,
        ..Default::default()
    }))
}

/// The page's `ScheduledServerJS` data blobs.
fn sjs_blobs(html: &str) -> Vec<serde_json::Value> {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"data-sjs>(\{.*?ScheduledServerJS.*?\})</script>").unwrap())
        .captures_iter(html)
        .filter_map(|c| serde_json::from_str(&c[1]).ok())
        .collect()
}

/// The ad's `snapshot` in the Ad Library page's data.
fn ad_snapshot(blobs: &[serde_json::Value]) -> Option<serde_json::Value> {
    for b in blobs {
        for key in ["deeplink_ad_archive", "deeplinkAdCard"] {
            let mut found = Vec::new();
            crate::extract::util::find_values(b, key, &mut found);
            if let Some(s) = found.iter().find_map(|v| v.get("snapshot").filter(|s| s.is_object())) {
                return Some(s.clone());
            }
        }
    }
    None
}

/// The formats of one of an ad's videos or cards (SD/HD, with and without a watermark).
fn ad_formats(v: &serde_json::Value) -> Vec<Format> {
    [("watermarked_video_sd_url", "sd-wmk", -3), ("video_sd_url", "sd", -2), ("watermarked_video_hd_url", "hd-wmk", -1), ("video_hd_url", "hd", 0)]
        .iter()
        .filter_map(|(k, id, pref)| {
            let u = jstr(v, &[k]).filter(|u| u.starts_with("http"))?;
            let mut f = Format::http(id, &u, "mp4");
            f.preference = Some(*pref);
            if id.ends_with("-wmk") {
                f.format_note = Some("watermarked".into());
            }
            Some(f)
        })
        .collect()
}

/// A Facebook Ad Library entry: its video, or its videos as a playlist.
async fn ad(http: &Http, url: &str, id: &str, which: Option<usize>) -> Result<Extracted> {
    let page = format!("https://www.facebook.com/ads/library/?id={id}");
    let html = match http.get_text(&page, &[ACCEPT, ("Sec-Fetch-Mode", "navigate")]).await {
        Ok((_, h)) => h,
        // A "Client challenge" page that wants a script run first.
        Err(e) if e.code == "HTTP_FORBIDDEN" => return Err(ExtractError::blocked("facebook.com")),
        Err(e) => return Err(e),
    };
    let snap = ad_snapshot(&sjs_blobs(&html)).ok_or_else(|| {
        if html.contains("__rd_verify") {
            ExtractError::blocked("facebook.com")
        } else {
            ExtractError::unavailable("Facebook: no such ad, or the Ad Library hid it")
        }
    })?;
    let clean = |s: Option<String>| s.filter(|s| !s.trim().is_empty() && !s.starts_with("{{product."));
    let title = clean(jstr(&snap, &["title"])).unwrap_or_else(|| {
        let parts: Vec<String> = ["display_format", "page_name"].iter().filter_map(|k| jstr(&snap, &[k])).filter(|s| !s.is_empty()).collect();
        parts.join(" by ")
    });
    let desc = clean(jstr(&snap, &["body", "text"])).or_else(|| clean(jstr(&snap, &["link_description"])));
    let items: Vec<&serde_json::Value> = ["videos", "cards"]
        .iter()
        .flat_map(|k| snap[*k].as_array().into_iter().flatten())
        .filter(|v| !ad_formats(v).is_empty())
        .collect();
    if items.is_empty() {
        return Err(ExtractError::unavailable("Facebook: this ad has no video"));
    }
    let base = url.split('#').next().unwrap_or(url);
    let one = |n: usize| {
        let v = items[n - 1];
        Media {
            id: if items.len() == 1 { id.to_string() } else { format!("{id}_{n}") },
            title: clean(jstr(v, &["title"])).unwrap_or_else(|| title.clone()),
            extractor: "facebook:ads".into(),
            webpage_url: base.to_string(),
            description: clean(jstr(v, &["body"])).or_else(|| clean(jstr(v, &["link_description"]))).or_else(|| desc.clone()),
            uploader: jstr(&snap, &["page_name"]),
            uploader_id: jstr(&snap, &["page_id"]),
            like_count: crate::extract::util::ju64(&snap, &["page_like_count"]),
            thumbnail: jstr(v, &["video_preview_image_url"]).filter(|u| u.starts_with("http")),
            formats: ad_formats(v),
            ..Default::default()
        }
    };
    if let Some(n) = which {
        if n == 0 || n > items.len() {
            return Err(ExtractError::unavailable(format!("Facebook: this ad has no video {n}")));
        }
        return Ok(Extracted::Video(one(n)));
    }
    if items.len() == 1 {
        return Ok(Extracted::Video(one(1)));
    }
    Ok(Extracted::Playlist(crate::extract::Playlist {
        id: id.to_string(),
        title: one(1).title,
        extractor: "facebook:ads".into(),
        webpage_url: base.to_string(),
        uploader: jstr(&snap, &["page_name"]),
        entries: (1..=items.len())
            .map(|n| {
                let m = one(n);
                crate::extract::Entry { url: format!("{base}{AD_VIDEO}{n}"), id: Some(m.id), title: Some(m.title), duration: None, uploader: m.uploader }
            })
            .collect(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn other_links() {
        let page = |u: &str| assert_eq!(kind(u), Some(Kind::Page), "{u}");
        page("https://www.facebook.com/maxlayn/posts/10153807558977570");
        page("https://m.facebook.com/story.php?story_fbid=1035862816472149&id=116132035111903");
        page("https://www.facebook.com/groups/1024490957622648/permalink/1396382447100162/");
        page("https://www.facebook.com/groups/1645456212344334/posts/3737828833107051/");
        page("https://www.facebook.com/attn/posts/pfbid0j1Czf2gGDVqeQ8KiMLFm3pWN8GxsQmeRrVhimWDzMuKQoR8r4b1knNsejELmUgyhl");
        page("https://www.facebook.com/permalink.php?story_fbid=pfbid0fqQuVEQyXRa9Dp4RcaTR14KHU3uULHV1EK7eckNXSH63JMuoALsAvVCJ97zAGitil&id=100068861234290");
        page("https://www.facebook.com/ChristyClarkForBC/videos/vb.22819070941/10153870694020942/?type=2&theater");
        page("facebook:544765982287235");
        page("https://zh-hk.facebook.com/peoplespower/videos/1135894589806027/");
        page("https://www.facebookwkhpilnemxj7asaniu7vnjjbiltxjqhye3mhbshg7kx5tfyd.onion/video.php?v=274175099429670");
        page("https://www.facebook.com/watch/live/?v=1823658634322275");
        page("https://www.facebook.com/watchparty/211641140192478");
        page("https://m.facebook.com/events/1509582499515440");
        page("https://www.facebook.com/groups/1513990329015294/posts/d41d8cd9/2013209885760000/?app=fbl");
        assert_eq!(
            kind("https://www.facebook.com/plugins/video.php?href=https%3A%2F%2Fwww.facebook.com%2Fgov.sg%2Fvideos%2F10154383743583686%2F&show_text=0&width=560"),
            Some(Kind::Plugin("https://www.facebook.com/gov.sg/videos/10154383743583686/".into()))
        );
        assert_eq!(
            kind("https://www.facebook.com/flx/warn/?h=TAQHsoToz&u=https%3A%2F%2Fwww.youtube.com%2Fwatch%3Fv%3DpO8h3EaFRdo&s=1"),
            Some(Kind::Redirect("https://www.youtube.com/watch?v=pO8h3EaFRdo".into()))
        );
        assert_eq!(kind("https://es-la.facebook.com/ads/library/?id=901230958115569"), Some(Kind::Ad("901230958115569".into(), None)));
        assert_eq!(kind("https://www.facebook.com/ads/library/?id=1#dx-video=2"), Some(Kind::Ad("1".into(), Some(2))));
        assert_eq!(kind("https://www.facebook.com/groups/abc/"), None);
        assert_eq!(kind("https://www.facebook.com/events/"), None);
    }

    #[test]
    fn ads() {
        let html = r#"<script type="application/json" data-sjs>{"require":[["ScheduledServerJS","handle",null,[{"__bbox":{"require":[["x","y",null,[{"__bbox":{"result":{"data":{"ad_library_main":{"deeplink_ad_archive_result":{"deeplink_ad_archive":{"snapshot":{"title":"{{product.name}}","display_format":"VIDEO","page_name":"Kandao","page_id":"7","body":{"text":"Hello"},"videos":[{"video_sd_url":"https://v/sd.mp4","video_hd_url":"https://v/hd.mp4","video_preview_image_url":"https://v/p.jpg"}],"cards":[]}}}}}}}}]]]}}]]]}</script>"#;
        let snap = ad_snapshot(&sjs_blobs(html)).unwrap();
        assert_eq!(jstr(&snap, &["page_name"]).as_deref(), Some("Kandao"));
        let f = ad_formats(&snap["videos"][0]);
        assert_eq!(f.iter().map(|f| f.format_id.as_str()).collect::<Vec<_>>(), ["sd", "hd"]);
    }

    #[test]
    fn links_and_page_data() {
        assert_eq!(video_id("https://www.facebook.com/facebook/videos/10153231379946729/").as_deref(), Some("10153231379946729"));
        assert_eq!(video_id("https://www.facebook.com/watch/?v=10153231379946729").as_deref(), Some("10153231379946729"));
        assert_eq!(video_id("https://www.facebook.com/reel/1195289147628387").as_deref(), Some("1195289147628387"));
        assert_eq!(video_id("https://www.facebook.com/page/videos/some-slug/123456789012/").as_deref(), Some("123456789012"));
        assert!(matches("https://www.facebook.com/share/v/1AbCdEf/"));
        assert!(matches("https://fb.watch/abcD12/"));
        assert!(!matches("https://www.facebook.com/facebook"));
        let html = r#"x"videoDeliveryLegacyFields":{"browser_native_sd_url":"https:\/\/v\/other_sd.mp4","browser_native_hd_url":null,"id":"1"}y
            "videoDeliveryLegacyFields":{"dash_manifest_url":null,"browser_native_sd_url":"https:\/\/v\/sd.mp4?a=1&b=2","browser_native_hd_url":"https:\/\/v\/hd.mp4","id":"42"}"#;
        assert_eq!(native_urls(html, Some("42")), (Some("https://v/sd.mp4?a=1&b=2".into()), Some("https://v/hd.mp4".into())));
        assert_eq!(native_urls(html, Some("7")).0.as_deref(), Some("https://v/other_sd.mp4"));
        assert_eq!(native_urls(r#"{"hd_src":"https:\/\/v\/h.mp4","sd_src":"https:\/\/v\/s.mp4"}"#, None).1.as_deref(), Some("https://v/h.mp4"));
    }
}
