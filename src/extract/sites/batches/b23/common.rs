//! Helpers shared by the batch-23 sites (the first part copied from batch 20's `common.rs`): pages fetched with bot
//! checks reported as such, requests that keep the status of a refusal, tag attributes, Next.js data, JW Player media
//! through dx's JW extractor. Batch 23 adds Brightcove media through dx's Brightcove extractor, Zype's player API
//! (America's Test Kitchen, This Old House) and Bell Media's 9c9media API (CP24, as batch 12's CTV News reads it).

use crate::extract::sites::jwplayer;
use crate::extract::util::{date_from_unix, enc, host, html_unescape, jnum, jstr, unix_from_iso, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle, Thumbnail};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

pub fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).unwrap())
}

/// Whether `body` is a bot check (Cloudflare, Akamai's "Access Denied") rather than the page asked for.
pub fn is_challenge(body: &str) -> bool {
    let head: String = body.chars().take(6000).collect::<String>().to_ascii_lowercase();
    head.contains("<title>just a moment...</title>")
        || head.contains("<title>access denied</title>")
        || head.contains("challenges.cloudflare.com")
        || head.contains("captcha-delivery.com")
}

/// GET `url` whatever the status: (status, final URL, body). Sends the `--cookies` that apply and `--add-header`s; a
/// Cloudflare challenge or Akamai refusal is answered BLOCKED.
pub async fn get_status(http: &Http, url: &str, headers: &[(&str, &str)]) -> Result<(u16, String, String)> {
    let mut rb = http.client().get(url);
    if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("user-agent")) {
        rb = rb.header("User-Agent", &http.user_agent);
    }
    if let Some(c) = http.cookie_header(url) {
        rb = rb.header("Cookie", c);
    }
    for (k, v) in &http.extra_headers {
        rb = rb.header(k.as_str(), v.as_str());
    }
    for (k, v) in headers {
        rb = rb.header(*k, *v);
    }
    let r = rb.send().await.map_err(|e| ExtractError::new("NETWORK", format!("{url}: {e}")))?;
    if r.headers().get("cf-mitigated").and_then(|v| v.to_str().ok()) == Some("challenge") {
        return Err(ExtractError::blocked(&host(url)));
    }
    let status = r.status().as_u16();
    let final_url = r.url().to_string();
    let body = r.text().await.map_err(|e| ExtractError::new("NETWORK", e.to_string()))?;
    if status >= 400 && is_challenge(&body) {
        return Err(ExtractError::blocked(&host(url)));
    }
    Ok((status, final_url, body))
}

/// A page of `site`: (final URL, body). 404/410 is "not found", a bot check BLOCKED.
pub async fn page(http: &Http, url: &str, site: &str) -> Result<(String, String)> {
    let (status, final_url, body) = get_status(http, url, &[]).await?;
    match status {
        200..=299 if is_challenge(&body) => Err(ExtractError::blocked(site)),
        200..=299 => Ok((final_url, body)),
        404 | 410 => Err(ExtractError::unavailable(format!("{site}: page not found"))),
        403 => Err(ExtractError::blocked(site)),
        s => Err(ExtractError::new("HTTP_STATUS", format!("{site}: {url} answered {s}"))),
    }
}

/// The attributes of one HTML start tag, names lowercased and values HTML-decoded.
pub fn attrs(tag: &str) -> BTreeMap<String, String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    re(&RE, r#"(?s)([A-Za-z_:@][-A-Za-z0-9_:.@]*)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'=<>`]+))"#)
        .captures_iter(tag)
        .map(|c| {
            let v = c.get(2).or(c.get(3)).or(c.get(4)).map(|m| m.as_str()).unwrap_or("");
            (c[1].to_ascii_lowercase(), html_unescape(v))
        })
        .collect()
}

/// Next.js's `__NEXT_DATA__` blob.
pub fn next_data(html: &str) -> Option<Value> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let c = re(&RE, r#"(?s)<script[^>]+id=["']__NEXT_DATA__["'][^>]*>(.*?)</script>"#).captures(html)?;
    serde_json::from_str(c[1].trim()).ok()
}

/// HTML with its tags removed, entities decoded and blank runs collapsed.
pub fn clean_html(s: &str) -> String {
    static TAG: OnceLock<Regex> = OnceLock::new();
    static BR: OnceLock<Regex> = OnceLock::new();
    let s = re(&BR, r"(?i)<br\s*/?>|</p>\s*<p[^>]*>").replace_all(s, "\n");
    let s = re(&TAG, r"(?s)<[^>]+>").replace_all(&s, "");
    html_unescape(&s)
        .lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

/// JW Player media `id` as a video (from JW's public feed), attributed to `extractor` and `page`.
pub async fn jw_media(http: &Http, id: &str, extractor: &str, page: &str) -> Result<Media> {
    let feed = http.get_json(&format!("https://cdn.jwplayer.com/v2/media/{id}"), &[]).await.map_err(|e| {
        if e.code == "NOT_FOUND" {
            ExtractError::unavailable(format!("{extractor}: video not found"))
        } else {
            e
        }
    })?;
    let item = feed["playlist"].as_array().and_then(|a| a.first()).ok_or_else(|| ExtractError::unavailable("JW Player: media not found"))?;
    jwplayer::media_from_item(item, extractor, page)
}

/// The payload of a JWT (not verified), as JSON.
pub fn jwt_payload(token: &str) -> Option<Value> {
    let part = token.split('.').nth(1)?;
    serde_json::from_slice(&crate::extract::util::base64_decode(part)?).ok()
}

/// Sets a media's timestamp and upload date from a Unix time.
pub fn set_time(m: &mut Media, ts: Option<i64>) {
    if let Some(t) = ts {
        m.timestamp = Some(t);
        m.upload_date = Some(date_from_unix(t));
    }
}

/// A Brightcove player link (`players.brightcove.net/...?videoId=`) as one video, through dx's Brightcove extractor.
pub async fn brightcove_media(http: &Http, link: &str) -> Result<Media> {
    match crate::extract::sites::brightcove::extract(http, link).await? {
        Extracted::Video(m) => Ok(m),
        _ => Err(ExtractError::parse("Brightcove: the link is not a single video")),
    }
}

/// The Brightcove player link of `video` in `account`'s `player`.
pub fn brightcove_link(account: &str, player: &str, video: &str) -> String {
    format!("https://players.brightcove.net/{account}/{player}_default/index.html?videoId={video}")
}

/// The `key: '<value>'` of a JavaScript object literal.
fn js_attr(src: &str, key: &str) -> Option<String> {
    Regex::new(&format!(r#"\b{key}\s*:\s*['"]([^'"]+)['"]"#)).ok()?.captures(src).map(|c| c[1].to_string())
}

/// A Zype video (`player.zype.com/embed/<id>.js?api_key=<key>`, yt-dlp's `ZypeIE`): the player's JSON answer holds
/// the HLS manifest (or MP4/M4A outputs) and the video's metadata. `site` names it in messages.
pub async fn zype_media(http: &Http, id: &str, api_key: &str, site: &str, webpage_url: &str) -> Result<Media> {
    let api = format!("https://player.zype.com/embed/{id}.json?api_key={}", enc(api_key));
    let (status, v) = http.get_json_status(&api, &[]).await?;
    if status >= 400 {
        let msg = jstr(&v, &["message"]).unwrap_or_else(|| format!("the player answered {status}"));
        let low = msg.to_ascii_lowercase();
        return Err(if matches!(status, 401 | 403) || low.contains("subscri") || low.contains("entitle") {
            ExtractError::login(format!("{site}: {msg}"))
        } else {
            ExtractError::unavailable(format!("{site}: {msg}"))
        });
    }
    let resp = &v["response"];
    let video = &resp["video"];
    let mut formats = Vec::new();
    let mut tracks: Vec<Value> = Vec::new();
    if let Some(body) = resp["body"].as_object() {
        for o in body.get("outputs").and_then(Value::as_array).into_iter().flatten() {
            let Some(u) = jstr(o, &["url"]) else { continue };
            let name = jstr(o, &["name"]).unwrap_or_default();
            if name == "m3u8" {
                formats.push(Format::hls("hls", &u));
                continue;
            }
            let audio = matches!(name.as_str(), "m4a" | "mp3");
            let mut f = Format::http(&name, &u, if audio { &name } else { "mp4" });
            f.tbr = jnum(o, &["bitrate"]);
            if audio {
                f.vcodec = Some("none".into());
            } else {
                f.height = jnum(o, &["height"]).map(|h| h as u32);
                f.width = jnum(o, &["width"]).map(|w| w as u32);
            }
            formats.push(f);
        }
        tracks = body.get("subtitles").and_then(Value::as_array).cloned().unwrap_or_default();
    } else if let Some(body) = resp["body"].as_str() {
        static M3U8: OnceLock<Regex> = OnceLock::new();
        static SOURCE: OnceLock<Regex> = OnceLock::new();
        static TRACKS: OnceLock<Regex> = OnceLock::new();
        let mut m3u8 = re(&M3U8, r#"["']([^"']+\.m3u8[^"']*)["']"#).captures(body).map(|c| c[1].replace("\\/", "/"));
        if m3u8.is_none() {
            // A Verizon Media (Uplynk) source: `sources: [{integration: 'verizon-media', id: '<asset>'}]`.
            if let Some(src) = re(&SOURCE, r"(?s)sources\s*:\s*\[\s*(\{.+?\})\s*\]").captures(body) {
                if js_attr(&src[1], "integration").as_deref() == Some("verizon-media") {
                    m3u8 = js_attr(&src[1], "id").map(|a| format!("https://content.uplynk.com/{a}.m3u8"));
                }
            }
        }
        let m3u8 = m3u8.ok_or_else(|| ExtractError::unavailable(format!("{site}: the Zype player has no stream for this video")))?;
        formats.push(Format::hls("hls", &m3u8));
        if let Some(c) = re(&TRACKS, r"textTracks\s*:\s*(\[[^\]]+\])").captures(body) {
            tracks = serde_json::from_str::<Vec<Value>>(&c[1]).unwrap_or_default();
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable(format!("{site}: the Zype player has no stream for this video")));
    }
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for t in &tracks {
        let Some(u) = jstr(t, &["file"]).or_else(|| jstr(t, &["src"])) else { continue };
        let lang = jstr(t, &["label"]).unwrap_or_else(|| "English".into());
        let ext = url_ext(&u).unwrap_or_else(|| "vtt".into());
        subtitles.entry(lang).or_default().push(Subtitle { url: u, ext, name: None });
    }
    let thumbnails: Vec<Thumbnail> = video["thumbnails"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| Some(Thumbnail { url: jstr(t, &["url"])?, width: jnum(t, &["width"]).map(|w| w as u32), height: jnum(t, &["height"]).map(|h| h as u32) }))
        .collect();
    let num = |k: &str| jnum(video, &[k]).or_else(|| jstr(video, &[k]).and_then(|s| s.parse().ok()));
    let mut m = Media {
        id: id.to_string(),
        title: jstr(video, &["title"]).unwrap_or_else(|| id.to_string()),
        extractor: site.into(),
        webpage_url: webpage_url.into(),
        description: ["description", "ott_description", "short_description"].iter().find_map(|k| jstr(video, &[k]).filter(|s| !s.is_empty())),
        duration: num("duration"),
        view_count: num("request_count").map(|n| n as u64),
        thumbnail: thumbnails.iter().max_by_key(|t| t.width.unwrap_or(0)).map(|t| t.url.clone()),
        thumbnails,
        formats,
        subtitles,
        ..Default::default()
    };
    set_time(&mut m, jstr(video, &["published_at"]).and_then(|t| unix_from_iso(&t)));
    Ok(m)
}

/// A clip of Bell Media's 9c9media content API (`9c9media:<destination>:<id>` in yt-dlp), as batch 12's CTV News
/// reads it. `site` names it in messages.
pub async fn ninecninemedia(http: &Http, destination: &str, content_id: &str, site: &str, url: &str) -> Result<Media> {
    let api = format!("https://capi.9c9media.com/destinations/{destination}/platforms/desktop/contents/{content_id}/");
    let content = http
        .get_json(&format!("{api}?$include=%5BMedia.Name,Season,ContentPackages.Duration,ContentPackages.Id%5D"), &[])
        .await
        .map_err(|e| match e.code {
            "NOT_FOUND" => ExtractError::unavailable(format!("{site}: clip {content_id} is gone")),
            _ => e,
        })?;
    let title = jstr(&content, &["Name"]).unwrap_or_else(|| content_id.to_string());
    let pkg_id = jnum(&content, &["ContentPackages", "0", "Id"])
        .map(|n| n as u64)
        .ok_or_else(|| ExtractError::unavailable(format!("{site}: this clip has no media")))?;
    let pkg_url = format!("{api}contentpackages/{pkg_id}/");
    let pkg = http.get_json(&format!("{pkg_url}?$include=%5BHasClosedCaptions%5D"), &[]).await?;
    if pkg["Constraints"]["Security"]["Type"].as_str().is_some_and(|t| !t.is_empty()) {
        return Err(ExtractError::drm(site));
    }
    if pkg["Constraints"]["Geo"]["Allowed"].as_bool() == Some(false) {
        return Err(ExtractError::new("GEO_BLOCKED", format!("{site}: this clip plays only in Canada")));
    }
    let mut subtitles = BTreeMap::new();
    if pkg["HasClosedCaptions"].as_bool() == Some(true) {
        subtitles.insert(
            "en".to_string(),
            vec![
                Subtitle { url: format!("{pkg_url}manifest.vtt"), ext: "vtt".into(), name: None },
                Subtitle { url: format!("{pkg_url}manifest.srt"), ext: "srt".into(), name: None },
            ],
        );
    }
    let thumbnails: Vec<Thumbnail> = content["Images"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| Some(Thumbnail { url: jstr(i, &["Url"])?, width: jnum(i, &["Width"]).map(|w| w as u32), height: jnum(i, &["Height"]).map(|h| h as u32) }))
        .collect();
    let mut m = Media {
        id: content_id.to_string(),
        title,
        extractor: "9c9media".into(),
        webpage_url: url.into(),
        description: jstr(&content, &["Desc"]).or(jstr(&content, &["ShortDesc"])),
        duration: jnum(&pkg, &["Duration"]).or(jnum(&content, &["ContentPackages", "0", "Duration"])),
        channel: jstr(&content, &["Media", "Name"]),
        tags: content["Tags"].as_array().into_iter().flatten().filter_map(|t| jstr(t, &["Name"])).collect(),
        thumbnail: thumbnails.iter().max_by_key(|t| t.width.unwrap_or(0)).map(|t| t.url.clone()),
        thumbnails,
        subtitles,
        formats: vec![Format::hls("hls", &format!("{pkg_url}manifest.m3u8"))],
        ..Default::default()
    };
    set_time(&mut m, jstr(&content, &["BroadcastDateTime"]).or(jstr(&pkg, &["ScheduleStartDateTime"])).and_then(|t| unix_from_iso(&t)));
    Ok(m)
}

/// A title from a URL slug: `the-big-match_vid123` -> `the big match`.
pub fn slug_title(slug: &str) -> String {
    slug.split('_').next().unwrap_or(slug).replace('-', " ").trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers() {
        let a = attrs(r#"<button alt="Anhören" data-audio-diraid="d9cc1856" data-x='a &amp; b' :sources="[1]">"#);
        assert_eq!(a["data-audio-diraid"], "d9cc1856");
        assert_eq!(a["data-x"], "a & b");
        assert_eq!(a[":sources"], "[1]");
        assert!(is_challenge("<html><head><title>Just a moment...</title>"));
        assert!(!is_challenge("<html><head><title>News</title>"));
        assert_eq!(clean_html("<p>a  <b>b</b></p><p>c &amp; d</p>"), "a b\nc & d");
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJleHAiOjEsImFjY2Vzc01ldGhvZHMiOlsiZnJlZSJdfQ.sig";
        assert_eq!(jwt_payload(jwt).unwrap()["exp"], 1);
        assert_eq!(slug_title("highlights-nadal-wins_vid1694147"), "highlights nadal wins");
        assert_eq!(brightcove_link("1", "default", "2"), "https://players.brightcove.net/1/default_default/index.html?videoId=2");
        assert_eq!(js_attr("{integration: 'verizon-media', id: \"abc\"}", "id").as_deref(), Some("abc"));
    }
}
