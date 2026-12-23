//! Helpers shared by the batch-29 sites (podcast link cleaning and HTML helpers copied from batch 24, the
//! `#dx-item=` convention from batch 05).

use crate::extract::util::{html_unescape, url_join, url_ext};
use crate::extract::{ExtractError, Format, Http, Result, Subtitle};
use serde_json::Value;
use std::collections::BTreeMap;
use regex::Regex;
use std::sync::OnceLock;

pub fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).expect("valid regex"))
}

/// A podcast enclosure link without the analytics redirect prefixes put in front of it (as yt-dlp's
/// `clean_podcast_url`): `https://flex.acast.com/audio.host/x.mp3` -> `https://audio.host/x.mp3`.
pub fn clean_podcast_url(url: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    let r = re(
        &RE,
        r"(?:(?:chtbl\.com/track|media\.blubrry\.com|play\.podtrac\.com|chrt\.fm/track|mgln\.ai/e)(?:/[^/.]+)?|(?:(?:dts|www)\.)?podtrac\.com/(?:pts/)?redirect\.[0-9a-z]{3,4}|flex\.acast\.com|pd(?:cn\.co|st\.fm)/e|[0-9]\.gum\.fm|pscrb\.fm/rss/p|tracking\.swap\.fm/track/[^/]+|clrtpod\.com/m)/",
    );
    let u = r.replace_all(url, "").into_owned();
    // `https://https://x` (a prefix whose target kept its own scheme) -> `https://x`.
    match u.split_once("://") {
        Some((s, rest)) if s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && rest.contains("://") => {
            let (s2, _) = rest.split_once("://").unwrap_or_default();
            if s2.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') { rest.to_string() } else { u }
        }
        _ => u,
    }
}

/// HTML as plain text: `<br>` and `</p>` become line breaks, tags go, entities are decoded, blank lines dropped.
pub fn clean_html(s: &str) -> String {
    static BR: OnceLock<Regex> = OnceLock::new();
    static TAG: OnceLock<Regex> = OnceLock::new();
    let s = re(&BR, r"(?i)<br\s*/?>|</p>").replace_all(s, "\n");
    let t = html_unescape(&re(&TAG, r"<[^>]+>").replace_all(&s, ""));
    t.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join("\n")
}

/// The audio codec a file extension usually carries.
pub fn audio_codec(ext: &str) -> &'static str {
    match ext {
        "m4a" | "aac" | "mp4" => "aac",
        "ogg" | "oga" => "vorbis",
        "opus" => "opus",
        "flac" => "flac",
        "wav" => "pcm",
        _ => "mp3",
    }
}

/// An audio-only file format for a podcast enclosure: tracking prefixes stripped, ext and codec from the link.
pub fn podcast_format(id: &str, url: &str) -> Format {
    let u = clean_podcast_url(url);
    let ext = crate::extract::util::url_ext(&u).filter(|x| (2..=4).contains(&x.len())).unwrap_or_else(|| "mp3".into());
    let id = if id.is_empty() { ext.clone() } else { id.to_string() };
    Format::http(&id, &u, &ext).audio_only(audio_codec(&ext))
}

/// The inner HTML of the first element whose `class` list holds `class` (nested elements of the same tag counted).
pub fn element_by_class(html: &str, class: &str) -> Option<String> {
    let open = Regex::new(&format!(r#"<([a-zA-Z0-9]+)\s[^>]*\bclass\s*=\s*["'](?:[^"']*\s)?{}(?:\s[^"']*)?["'][^>]*>"#, regex::escape(class))).ok()?;
    let m = open.captures(html)?;
    let tag = m.get(1)?.as_str().to_ascii_lowercase();
    let start = m.get(0)?.end();
    let any = Regex::new(&format!(r"(?i)<(/?){tag}\b[^>]*>")).ok()?;
    let mut depth = 1;
    for t in any.captures_iter(&html[start..]) {
        if &t[1] == "/" {
            depth -= 1;
            if depth == 0 {
                return Some(html[start..start + t.get(0)?.start()].to_string());
            }
        } else if !t[0].ends_with("/>") {
            depth += 1;
        }
    }
    Some(html[start..].to_string())
}

/// The attributes of an HTML tag (`<div a="1" b='2'>`), names lowercased, values unescaped.
pub fn attributes(tag: &str) -> std::collections::HashMap<String, String> {
    static ATTR: OnceLock<Regex> = OnceLock::new();
    re(&ATTR, r#"(?s)([a-zA-Z_:][-a-zA-Z0-9_:.]*)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>"']+))"#)
        .captures_iter(tag)
        .map(|c| {
            let v = c.get(2).or(c.get(3)).or(c.get(4)).map(|v| v.as_str()).unwrap_or("");
            (c[1].to_ascii_lowercase(), html_unescape(v))
        })
        .collect()
}

/// Sends a request built by `rb` (dx's User-Agent and the `--cookies` that apply added) and reads the answer whatever
/// its status: (status, body as JSON or `Null`). A Cloudflare challenge answers BLOCKED.
async fn send_json(http: &Http, url: &str, rb: reqwest::RequestBuilder, headers: &[(&str, &str)]) -> Result<(u16, Value)> {
    let (status, _, text) = send_text(http, url, rb, headers).await?;
    Ok((status, serde_json::from_str(&text).unwrap_or(Value::Null)))
}

/// Like [`send_json`], the body as text: (status, final URL, body). `headers` replace dx's own of the same name.
async fn send_text(http: &Http, url: &str, mut rb: reqwest::RequestBuilder, headers: &[(&str, &str)]) -> Result<(u16, String, String)> {
    let has = |name: &str| headers.iter().any(|(k, _)| k.eq_ignore_ascii_case(name));
    if !has("user-agent") {
        rb = rb.header("User-Agent", &http.user_agent);
    }
    if !has("accept-language") {
        rb = rb.header("Accept-Language", "en-US,en;q=0.9");
    }
    if let Some(c) = http.cookie_header(url).filter(|_| !has("cookie")) {
        rb = rb.header("Cookie", c);
    }
    for (k, v) in headers {
        rb = rb.header(*k, *v);
    }
    let r = rb.send().await.map_err(|e| ExtractError::new("NETWORK", format!("{url}: {e}")))?;
    if r.headers().get("cf-mitigated").and_then(|v| v.to_str().ok()) == Some("challenge") {
        return Err(ExtractError::blocked(&crate::extract::util::host(url)));
    }
    let status = r.status().as_u16();
    let final_url = r.url().to_string();
    let text = r.text().await.map_err(|e| ExtractError::new("NETWORK", e.to_string()))?;
    Ok((status, final_url, text))
}

/// GET a page whatever its status: (status, final URL, body).
pub async fn get_text_status(http: &Http, url: &str, headers: &[(&str, &str)]) -> Result<(u16, String, String)> {
    send_text(http, url, http.client().get(url), headers).await
}

/// GET whatever the answer's status and body: (status, JSON answer or `Null`), for APIs that answer a refusal with
/// an empty body (an AWS WAF 202).
pub async fn get_json_lenient(http: &Http, url: &str, headers: &[(&str, &str)]) -> Result<(u16, Value)> {
    send_json(http, url, http.client().get(url), headers).await
}

/// POST `body` as JSON whatever the answer's status: (status, JSON answer or `Null`).
pub async fn post_json_status(http: &Http, url: &str, body: &Value, headers: &[(&str, &str)]) -> Result<(u16, Value)> {
    let mut rb = http.client().post(url).body(body.to_string());
    if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-type")) {
        rb = rb.header("Content-Type", "application/json");
    }
    send_json(http, url, rb, headers).await
}

/// The JSON a Next.js page embeds (`<script id="__NEXT_DATA__">`).
pub fn next_data(html: &str) -> Option<Value> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let c = re(&RE, r#"(?s)<script[^>]+id=["']__NEXT_DATA__["'][^>]*>(.+?)</script>"#).captures(html)?;
    serde_json::from_str(&c[1]).ok()
}

const ITEM: &str = "#dx-item=";

/// `page` with the id of one of its items, for a playlist entry that a second call extracts alone.
pub fn item_link(page: &str, id: &str) -> String {
    format!("{}{ITEM}{}", page.split('#').next().unwrap_or(page), crate::extract::util::enc(id))
}

/// The page without an item id, and the item id when there is one.
pub fn split_item(url: &str) -> (String, Option<String>) {
    match url.split_once(ITEM) {
        Some((base, id)) => {
            let id = url::form_urlencoded::parse(format!("i={id}").as_bytes()).next().map(|(_, v)| v.into_owned());
            (base.to_string(), id.filter(|i| !i.is_empty()))
        }
        None => (url.split('#').next().unwrap_or(url).to_string(), None),
    }
}

/// The media of the first `<video>` or `<audio>` element of a page (yt-dlp's `_parse_html5_media_entries`): its
/// sources as formats, its `<track>`s as subtitles (by language), and its poster. Links are resolved against `base`.
pub fn html5_media(base: &str, html: &str) -> Option<(Vec<Format>, BTreeMap<String, Vec<Subtitle>>, Option<String>)> {
    html5_element(base, html).filter(|(f, _, _)| !f.is_empty())
}

/// Like [`html5_media`], also for an element whose sources a script sets (no formats then).
pub fn html5_element(base: &str, html: &str) -> Option<(Vec<Format>, BTreeMap<String, Vec<Subtitle>>, Option<String>)> {
    static MEDIA: OnceLock<Regex> = OnceLock::new();
    static SOURCE: OnceLock<Regex> = OnceLock::new();
    static TRACK: OnceLock<Regex> = OnceLock::new();
    let c = re(&MEDIA, r"(?is)(<(video|audio)\b[^>]*>)(.*?)</(?:video|audio)>").captures(html)?;
    let open = attributes(&c[1]);
    let audio = c[2].eq_ignore_ascii_case("audio");
    let inner = &c[3];
    let mut srcs: Vec<std::collections::HashMap<String, String>> = Vec::new();
    if open.get("src").is_some_and(|s| !s.is_empty()) {
        srcs.push(open.clone());
    }
    for s in re(&SOURCE, r"(?is)<source\b[^>]*>").find_iter(inner) {
        srcs.push(attributes(s.as_str()));
    }
    let mut formats = Vec::new();
    for (i, a) in srcs.iter().enumerate() {
        let Some(src) = a.get("src").filter(|s| !s.is_empty()) else { continue };
        let u = url_join(base, src);
        let ty = a.get("type").map(|t| t.to_ascii_lowercase()).unwrap_or_default();
        if ty.contains("mpegurl") || url_ext(&u).as_deref() == Some("m3u8") {
            formats.push(Format::hls(&format!("hls-{i}"), &u));
            continue;
        }
        if ty.contains("dash") || url_ext(&u).as_deref() == Some("mpd") {
            formats.push(Format::dash(&format!("dash-{i}"), &u));
            continue;
        }
        let ext = url_ext(&u)
            .or_else(|| crate::extract::util::mime_ext(&ty).map(str::to_string))
            .unwrap_or_else(|| if audio { "mp3".into() } else { "mp4".into() });
        let label = ["label", "res", "data-res", "title"].iter().find_map(|k| a.get(*k)).cloned();
        let height = label.as_deref().and_then(|l| l.trim_end_matches(['p', 'P']).parse::<u32>().ok());
        let id = label.clone().unwrap_or_else(|| format!("{ext}-{i}"));
        let mut f = Format::http(&id, &u, &ext);
        f.height = height;
        if audio {
            f = f.audio_only(audio_codec(&ext));
        }
        formats.push(f);
    }
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for t in re(&TRACK, r"(?is)<track\b[^>]*>").find_iter(inner) {
        let a = attributes(t.as_str());
        if !matches!(a.get("kind").map(String::as_str), None | Some("subtitles" | "captions")) {
            continue;
        }
        let Some(src) = a.get("src").filter(|s| !s.is_empty()) else { continue };
        let u = url_join(base, src);
        let lang = a.get("srclang").or_else(|| a.get("label")).cloned().unwrap_or_else(|| "und".into());
        let ext = url_ext(&u).unwrap_or_else(|| "vtt".into());
        subtitles.entry(lang).or_default().push(Subtitle { url: u, ext, name: a.get("label").cloned() });
    }
    let poster = open.get("poster").filter(|p| !p.is_empty()).map(|p| url_join(base, p));
    Some((formats, subtitles, poster))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html5() {
        let h = r#"<video poster="/p.jpg" data-x><source src="/v/a.mp4" type="video/mp4" label="720p"><source src="https://h/x.m3u8" type="application/x-mpegURL"><track kind="captions" src="/s/en.srt" srclang="en" label="English"></video>"#;
        let (f, s, p) = html5_media("https://site.com/library/x", h).unwrap();
        assert_eq!(f.len(), 2);
        assert_eq!((f[0].url.as_str(), f[0].height), ("https://site.com/v/a.mp4", Some(720)));
        assert_eq!(f[1].protocol, crate::extract::Protocol::M3u8);
        assert_eq!(s["en"][0].url, "https://site.com/s/en.srt");
        assert_eq!(p.as_deref(), Some("https://site.com/p.jpg"));
        assert!(html5_media("https://a/", "<p>no media</p>").is_none());
        let l = item_link("https://beta.prx.org/stories/1#x", "2");
        assert_eq!(split_item(&l), ("https://beta.prx.org/stories/1".into(), Some("2".into())));
    }

    #[test]
    fn podcast_urls() {
        assert_eq!(clean_podcast_url("https://flex.acast.com/audio.guim.co.uk/2026/x.mp3"), "https://audio.guim.co.uk/2026/x.mp3");
        assert_eq!(
            clean_podcast_url("https://www.podtrac.com/pts/redirect.mp3/chtbl.com/track/5899E/traffic.megaphone.fm/HSW.mp3"),
            "https://traffic.megaphone.fm/HSW.mp3"
        );
        assert_eq!(clean_podcast_url("https://sphinx.acast.com/s/e/media.mp3"), "https://sphinx.acast.com/s/e/media.mp3");
        assert_eq!(
            clean_podcast_url("https://pscrb.fm/rss/p/clrtpod.com/m/mgln.ai/e/p1819/traffic.megaphone.fm/IMP.mp3?u=1"),
            "https://traffic.megaphone.fm/IMP.mp3?u=1"
        );
        assert_eq!(
            clean_podcast_url("https://podtrac.com/pts/redirect.mp3/pscrb.fm/rss/p/traffic.omny.fm/d/clips/a/audio.mp3?utm_source=Podcast"),
            "https://traffic.omny.fm/d/clips/a/audio.mp3?utm_source=Podcast"
        );
        assert_eq!(clean_podcast_url("https://tracking.swap.fm/track/WyZnd/nbc.simplecastaudio.com/a/default.mp3"), "https://nbc.simplecastaudio.com/a/default.mp3");
        let f = podcast_format("", "https://pdst.fm/e/a.b/c.m4a?x=1");
        assert_eq!((f.url.as_str(), f.ext.as_str(), f.acodec.as_deref()), ("https://a.b/c.m4a?x=1", "m4a", Some("aac")));
    }

    #[test]
    fn html() {
        assert_eq!(clean_html("<p>Hi &amp; <b>you</b></p><p>there</p>"), "Hi & you\nthere");
        let h = r#"<div class="a ln-text-p b"><div>x</div><p>y</p></div><div>z</div>"#;
        assert_eq!(element_by_class(h, "ln-text-p").as_deref(), Some("<div>x</div><p>y</p>"));
        assert_eq!(element_by_class(h, "ln-text").as_deref(), None);
        let a = attributes(r#"<div id="x" data-title="A &amp; B" data-n='2'>"#);
        assert_eq!(a["data-title"], "A & B");
        assert_eq!(a["data-n"], "2");
    }
}
