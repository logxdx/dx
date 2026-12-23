//! Helpers shared by the batch-28 sites (the first part copied from batch 23's `common.rs`): pages fetched with bot
//! checks reported as such, requests that keep the status of a refusal, tag attributes, Next.js data, Brightcove media
//! through dx's Brightcove extractor. Batch 28 adds the `<video>`/`<source>` tags of a page (yt-dlp's
//! `_parse_html5_media_entries`) and Turner's NGTV media API (a copy of batch 23's Adult Swim code, for TBS).

use crate::extract::util::{date_from_unix, enc, host, html_unescape, jnum, jstr, url_join};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle};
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

/// The formats and text tracks of a page's first `<video>`/`<audio>` tag (its `src`, its `<source>` children and
/// `<track>`s), links resolved against `base` (yt-dlp's `_parse_html5_media_entries`).
pub fn html5_media(html: &str, base: &str) -> (Vec<Format>, BTreeMap<String, Vec<Subtitle>>) {
    static MEDIA: OnceLock<Regex> = OnceLock::new();
    static SOURCE: OnceLock<Regex> = OnceLock::new();
    static TRACK: OnceLock<Regex> = OnceLock::new();
    let mut formats: Vec<Format> = Vec::new();
    let mut subs: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    let Some(c) = re(&MEDIA, r"(?is)<(video|audio)\b([^>]*)>(.*?)</(?:video|audio)>").captures(html) else {
        return (formats, subs);
    };
    let audio = c[1].eq_ignore_ascii_case("audio");
    let mut add = |src: &str, ty: Option<&str>, label: Option<&str>| {
        let src = src.trim();
        if src.is_empty() || src.starts_with("blob:") {
            return;
        }
        let u = url_join(base, src);
        if formats.iter().any(|f| f.url == u) {
            return;
        }
        let ty = ty.unwrap_or("").to_ascii_lowercase();
        let n = formats.len();
        let f = if ty.contains("mpegurl") || u.contains(".m3u8") {
            Format::hls(&format!("hls-{n}"), &u)
        } else if ty.contains("dash") || u.contains(".mpd") {
            Format::dash(&format!("dash-{n}"), &u)
        } else {
            let ext = crate::extract::util::mime_ext(&ty)
                .map(str::to_string)
                .or_else(|| crate::extract::util::url_ext(&u))
                .unwrap_or_else(|| if audio { "mp3".into() } else { "mp4".into() });
            let id = label.map(str::to_string).unwrap_or_else(|| format!("http-{n}"));
            let mut f = Format::http(&id, &u, &ext);
            if let Some(h) = label.and_then(|l| l.trim_end_matches(['p', 'P']).parse::<u32>().ok()) {
                f.height = Some(h);
            }
            if audio {
                f = f.audio_only(&ext);
            }
            f
        };
        formats.push(f);
    };
    let a = attrs(&c[2]);
    if let Some(src) = a.get("src") {
        add(src, a.get("type").map(String::as_str), None);
    }
    for s in re(&SOURCE, r"(?is)<source\b([^>]*)>").captures_iter(&c[3]) {
        let a = attrs(&s[1]);
        if let Some(src) = a.get("src") {
            let label = a.get("label").or(a.get("res")).or(a.get("data-res")).or(a.get("title")).map(String::as_str);
            add(src, a.get("type").map(String::as_str), label);
        }
    }
    for t in re(&TRACK, r"(?is)<track\b([^>]*)>").captures_iter(&c[3]) {
        let a = attrs(&t[1]);
        let kind = a.get("kind").map(|k| k.to_ascii_lowercase()).unwrap_or_else(|| "subtitles".into());
        let Some(src) = a.get("src").filter(|_| kind == "subtitles" || kind == "captions") else { continue };
        let lang = a.get("srclang").cloned().unwrap_or_else(|| "en".into());
        let u = url_join(base, src);
        let ext = crate::extract::util::url_ext(&u).unwrap_or_else(|| "vtt".into());
        subs.entry(lang).or_default().push(Subtitle { url: u, ext, name: a.get("label").cloned() });
    }
    (formats, subs)
}

/// The path an Akamai SPE token covers: the manifest's directory with a `*`.
fn secure_path(u: &str) -> Option<String> {
    let rest = u.split_once("://")?.1;
    let path = &rest[rest.find('/')?..];
    let path = path.split('?').next().unwrap_or(path);
    Some(format!("{}*", &path[..=path.rfind('/')?]))
}

fn xml_text(xml: &str, tag: &str) -> Option<String> {
    let start = xml.find(&format!("<{tag}>"))? + tag.len() + 2;
    let end = start + xml[start..].find(&format!("</{tag}>"))?;
    Some(xml[start..end].trim().to_string()).filter(|s| !s.is_empty())
}

/// An HLS link signed with an Akamai SPE token from NGTV's tokenizer (`query`: the site's tokenizer parameters).
async fn spe_token(http: &Http, m3u8: &str, query: &[(String, String)], site: &str) -> Result<String> {
    let path = secure_path(m3u8).ok_or_else(|| ExtractError::parse(format!("{site}: bad stream link")))?;
    let mut u = format!("https://token.ngtv.io/token/token_spe?path={}", enc(&path));
    for (k, v) in query {
        u.push_str(&format!("&{}={}", enc(k), enc(v)));
    }
    let (status, _, xml) = get_status(http, &u, &[]).await?;
    if let Some(msg) = xml_text(&xml, "msg") {
        return Err(ExtractError::unavailable(format!("{site}: {msg}")));
    }
    if status >= 400 {
        return Err(ExtractError::new("HTTP_STATUS", format!("{site}: the stream tokenizer answered {status}")));
    }
    Ok(match xml_text(&xml, "token") {
        Some(t) => format!("{m3u8}?hdnea={t}"),
        None => m3u8.to_string(),
    })
}

/// What NGTV says of a media id: its HLS ladders, runtime and chapters (start, end).
pub struct Ngtv {
    pub formats: Vec<Format>,
    pub duration: Option<f64>,
    pub chapters: Vec<(f64, f64)>,
}

/// The HLS ladders of an NGTV media id (yt-dlp's `_extract_ngtv_info`), signed with `query`'s tokenizer parameters.
pub async fn ngtv(http: &Http, media_id: &str, query: &[(String, String)], site: &str) -> Result<Ngtv> {
    let v = http.get_json(&format!("https://medium.ngtv.io/media/{media_id}/tv"), &[]).await?;
    let tv = &v["media"]["tv"];
    let mut out = Ngtv { formats: Vec::new(), duration: None, chapters: Vec::new() };
    for kind in ["unprotected", "bulkaes"] {
        let s = &tv[kind];
        let Some(mut u) = jstr(s, &["secureUrl"]).or_else(|| jstr(s, &["url"])) else { continue };
        if jstr(s, &["playlistProtection"]).as_deref() == Some("spe") {
            u = spe_token(http, &u, query, site).await?;
        }
        out.formats.push(Format::hls(&format!("hls-{kind}"), &u));
        out.duration = jnum(s, &["totalRuntime"]).or(out.duration);
        if out.chapters.is_empty() {
            for c in s["contentSegments"].as_array().into_iter().flatten() {
                if let (Some(st), Some(d)) = (jnum(c, &["start"]), jnum(c, &["duration"])) {
                    out.chapters.push((st, st + d));
                }
            }
        }
    }
    if out.formats.is_empty() && tv.as_object().is_some_and(|o| !o.is_empty()) {
        return Err(ExtractError::drm(site));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers() {
        let html = r#"<video poster="p.jpg"><source src="/v/a_720.mp4" type="video/mp4" label="720p"><source src="https://x/m.m3u8" type="application/x-mpegURL"><track kind="captions" src="/c.vtt" srclang="en"></video>"#;
        let (f, s) = html5_media(html, "https://site.com/page");
        assert_eq!(f.len(), 2);
        assert_eq!(f[0].url, "https://site.com/v/a_720.mp4");
        assert_eq!(f[0].height, Some(720));
        assert_eq!(f[1].url, "https://x/m.m3u8");
        assert_eq!(s["en"][0].url, "https://site.com/c.vtt");
        assert_eq!(secure_path("https://h.com/a/b/master.m3u8?x=1").as_deref(), Some("/a/b/*"));
        assert_eq!(xml_text("<auth><token>exp=1~hmac=ab</token></auth>", "token").as_deref(), Some("exp=1~hmac=ab"));
        assert_eq!(jwt_payload("x.eyJhIjoxfQ.y").unwrap()["a"], 1);
        assert_eq!(attrs(r#"<a data-x="1&amp;2" b='c'>"#)["data-x"], "1&2");
    }
}
