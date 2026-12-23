//! Helpers shared by the batch-39 sites (copied from batch 34): cached regexes, HTML attributes and elements, JS
//! object literals, dates, HTML5 media sources.
#![allow(dead_code)]

use crate::extract::util::{html_unescape, json_after_re};
use crate::extract::{Entry, Extracted, Media, Playlist};
use regex::Regex;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, OnceLock};

/// A compiled regex, cached by its pattern.
pub fn rx(pat: &str) -> Regex {
    static CACHE: OnceLock<Mutex<HashMap<String, Regex>>> = OnceLock::new();
    let m = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut g = m.lock().unwrap_or_else(|e| e.into_inner());
    g.entry(pat.to_string()).or_insert_with(|| Regex::new(pat).expect("valid pattern")).clone()
}

/// The first capture group of the first pattern in `pats` that matches `s`.
pub fn search(s: &str, pats: &[&str]) -> Option<String> {
    pats.iter().find_map(|p| rx(p).captures(s).and_then(|c| c.get(1)).map(|m| m.as_str().to_string()))
}

/// HTML as plain text: tags dropped, `<br>`/`</p>` as line breaks, entities decoded, blank lines dropped.
pub fn clean_html(s: &str) -> String {
    let t = rx(r"(?i)<br\s*/?>|</p>|</li>").replace_all(s, "\n");
    let t = rx(r"(?is)<(script|style)\b.*?</(script|style)>").replace_all(&t, "");
    let t = html_unescape(&rx(r"(?s)<[^>]+>").replace_all(&t, ""));
    t.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join("\n")
}

/// The attributes of one HTML start tag, names lowercased and values HTML-decoded.
pub fn attrs(tag: &str) -> BTreeMap<String, String> {
    rx(r#"(?s)([A-Za-z_:][-A-Za-z0-9_:.]*)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'=<>`]+))"#)
        .captures_iter(tag)
        .map(|c| {
            let v = c.get(2).or(c.get(3)).or(c.get(4)).map(|m| m.as_str()).unwrap_or("");
            (c[1].to_ascii_lowercase(), html_unescape(v))
        })
        .collect()
}

/// The inner HTML of the element that starts at byte `open_end` (just past its start tag `<tag ...>`), nested
/// elements of the same name counted.
fn inner_from(html: &str, tag: &str, open_end: usize) -> Option<String> {
    let re = rx(&format!(r"(?i)<(/?){}\b[^>]*>", regex::escape(tag)));
    let mut depth = 1;
    for m in re.captures_iter(&html[open_end..]) {
        let whole = m.get(0)?;
        if m[1].is_empty() {
            if !whole.as_str().ends_with("/>") {
                depth += 1;
            }
        } else {
            depth -= 1;
            if depth == 0 {
                return Some(html[open_end..open_end + whole.start()].to_string());
            }
        }
    }
    None
}

/// The inner HTML of the first element whose class list has `class` (yt-dlp's `get_element_by_class`).
pub fn element_by_class(html: &str, class: &str) -> Option<String> {
    let re = rx(&format!(
        r#"(?is)<([a-zA-Z][\w-]*)\b[^>]*\sclass\s*=\s*["'](?:[^"']*\s)?{}(?:\s[^"']*)?["'][^>]*>"#,
        regex::escape(class)
    ));
    let c = re.captures(html)?;
    inner_from(html, &c[1], c.get(0)?.end())
}

/// The start tag of the first element whose `id` is `id`.
pub fn start_tag_by_id(html: &str, id: &str) -> Option<String> {
    search(html, &[&format!(r#"(?is)(<[a-zA-Z][\w-]*\b[^>]*\sid\s*=\s*["']{}["'][^>]*>)"#, regex::escape(id))])
}

/// A Next.js page's `__NEXT_DATA__` JSON.
pub fn next_data(html: &str) -> Option<Value> {
    json_after_re(html, &rx(r#"<script[^>]+id=["']__NEXT_DATA__["'][^>]*>"#))
}

/// A bare `Media` with the fields every extractor sets.
pub fn media(extractor: &str, id: &str, title: &str, page: &str) -> Media {
    Media { id: id.into(), title: title.into(), extractor: extractor.into(), webpage_url: page.into(), ..Default::default() }
}

/// The balanced `{...}`/`[...]` (strings in either quote skipped) that starts at the first bracket after `from`.
pub fn balanced_at(text: &str, from: usize) -> Option<&str> {
    let b = text.as_bytes();
    let mut i = from;
    while i < b.len() && b[i] != b'{' && b[i] != b'[' {
        i += 1;
    }
    let start = i;
    let (mut depth, mut in_str, mut quote) = (0i32, false, b'"');
    while i < b.len() {
        let c = b[i];
        if in_str {
            if c == b'\\' {
                i += 2;
                continue;
            }
            if c == quote {
                in_str = false;
            }
        } else {
            match c {
                b'"' | b'\'' | b'`' => {
                    in_str = true;
                    quote = c;
                }
                b'{' | b'[' => depth += 1,
                b'}' | b']' => {
                    depth -= 1;
                    if depth == 0 {
                        return text.get(start..i + 1);
                    }
                }
                _ => {}
            }
        }
        i += 1;
    }
    None
}

/// The JS object literal right after the regex `marker`, read as JSON (through [`js_to_json`]).
pub fn js_object_after(text: &str, marker: &str) -> Option<Value> {
    let m = rx(marker).find(text)?;
    let lit = balanced_at(text, m.end())?;
    serde_json::from_str(lit).ok().or_else(|| serde_json::from_str(&js_to_json(lit)).ok())
}

/// A JavaScript object literal as JSON, the common cases yt-dlp's `js_to_json` covers: single-quoted and template
/// strings, unquoted keys, `undefined`/`void 0` as null, `!0`/`!1`, hex numbers, comments and trailing commas.
pub fn js_to_json(js: &str) -> String {
    let c: Vec<char> = js.chars().collect();
    let mut out = String::with_capacity(js.len() + 16);
    let mut i = 0;
    while i < c.len() {
        let ch = c[i];
        if ch == '"' || ch == '\'' || ch == '`' {
            let q = ch;
            i += 1;
            out.push('"');
            while i < c.len() && c[i] != q {
                let x = c[i];
                if x == '\\' && i + 1 < c.len() {
                    let n = c[i + 1];
                    match n {
                        '\'' | '`' => out.push(n),
                        'x' if i + 3 < c.len() => {
                            let hex: String = c[i + 2..i + 4].iter().collect();
                            out.push_str(&format!("\\u00{hex}"));
                            i += 2;
                        }
                        '\n' => {}
                        _ => {
                            out.push('\\');
                            out.push(n);
                        }
                    }
                    i += 2;
                    continue;
                }
                match x {
                    '"' => out.push_str("\\\""),
                    '\n' => out.push_str("\\n"),
                    '\r' => out.push_str("\\r"),
                    '\t' => out.push_str("\\t"),
                    _ => out.push(x),
                }
                i += 1;
            }
            out.push('"');
            i += 1;
            continue;
        }
        if ch == '/' && c.get(i + 1) == Some(&'*') {
            i += 2;
            while i + 1 < c.len() && !(c[i] == '*' && c[i + 1] == '/') {
                i += 1;
            }
            i += 2;
            continue;
        }
        if ch == '/' && c.get(i + 1) == Some(&'/') {
            while i < c.len() && c[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if ch == ',' {
            let mut j = i + 1;
            while j < c.len() && c[j].is_whitespace() {
                j += 1;
            }
            if j < c.len() && (c[j] == '}' || c[j] == ']') {
                i += 1;
                continue;
            }
        }
        if ch == '!' && (c.get(i + 1) == Some(&'0') || c.get(i + 1) == Some(&'1')) {
            out.push_str(if c[i + 1] == '0' { "true" } else { "false" });
            i += 2;
            continue;
        }
        if ch.is_ascii_alphabetic() || ch == '_' || ch == '$' {
            let start = i;
            while i < c.len() && (c[i].is_ascii_alphanumeric() || c[i] == '_' || c[i] == '$') {
                i += 1;
            }
            let word: String = c[start..i].iter().collect();
            let mut j = i;
            while j < c.len() && c[j].is_whitespace() {
                j += 1;
            }
            if j < c.len() && c[j] == ':' {
                out.push('"');
                out.push_str(&word);
                out.push('"');
            } else {
                match word.as_str() {
                    "true" | "false" | "null" => out.push_str(&word),
                    "void" => {
                        while i < c.len() && (c[i].is_whitespace() || c[i].is_ascii_digit()) {
                            i += 1;
                        }
                        out.push_str("null");
                    }
                    _ => out.push_str("null"),
                }
            }
            continue;
        }
        if ch == '0' && matches!(c.get(i + 1), Some('x') | Some('X')) {
            let start = i + 2;
            let mut j = start;
            while j < c.len() && c[j].is_ascii_hexdigit() {
                j += 1;
            }
            let hex: String = c[start..j].iter().collect();
            out.push_str(&u64::from_str_radix(&hex, 16).unwrap_or(0).to_string());
            i = j;
            continue;
        }
        if ch.is_ascii_digit() || ch == '-' || ch == '.' {
            let start = i;
            while i < c.len() && (c[i].is_ascii_alphanumeric() || c[i] == '.' || c[i] == '-' || c[i] == '+') {
                i += 1;
            }
            let num: String = c[start..i].iter().collect();
            let mut j = i;
            while j < c.len() && c[j].is_whitespace() {
                j += 1;
            }
            let num = if num.starts_with('.') { format!("0{num}") } else { num };
            if j < c.len() && c[j] == ':' {
                out.push_str(&format!("\"{num}\""));
            } else {
                out.push_str(&num);
            }
            continue;
        }
        out.push(ch);
        i += 1;
    }
    out
}

/// An integer from text with thousands separators (`1,050,343`, `6.133`).
pub fn str_to_int(s: &str) -> Option<u64> {
    let d: String = s.chars().filter(|c| c.is_ascii_digit()).collect();
    d.parse().ok()
}

/// POSTs a form (or, with `json`, a JSON body) and reads the answer as JSON whatever the HTTP status, for APIs that
/// explain a refusal in a JSON body (yt-dlp's `expected_status`). Returns (status, body).
pub async fn post_any_status(
    http: &crate::extract::Http,
    url: &str,
    form: &[(&str, &str)],
    json: Option<&Value>,
    headers: &[(&str, &str)],
) -> crate::extract::Result<(u16, Value)> {
    use crate::extract::ExtractError;
    let mut rb = http.client().post(url).header("User-Agent", &http.user_agent).header("Accept-Language", "en-US,en;q=0.9");
    if let Some(c) = http.cookie_header(url) {
        rb = rb.header("Cookie", c);
    }
    rb = match json {
        Some(j) => rb.header("Content-Type", "application/json").body(j.to_string()),
        None => rb
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(url::form_urlencoded::Serializer::new(String::new()).extend_pairs(form).finish()),
    };
    for (k, v) in headers {
        rb = rb.header(*k, *v);
    }
    let r = rb.send().await.map_err(|e| ExtractError::new("NETWORK", format!("{url}: {e}")))?;
    if r.headers().get("cf-mitigated").and_then(|v| v.to_str().ok()) == Some("challenge") {
        return Err(ExtractError::blocked(&crate::extract::util::host(url)));
    }
    let status = r.status().as_u16();
    let text = r.text().await.map_err(|e| ExtractError::new("NETWORK", e.to_string()))?;
    match serde_json::from_str(&text) {
        Ok(v) => Ok((status, v)),
        Err(_) if status >= 400 => Err(ExtractError::new(
            match status {
                401 | 403 => "HTTP_FORBIDDEN",
                404 | 410 => "NOT_FOUND",
                _ => "HTTP_STATUS",
            },
            format!("{url} answered {status}"),
        )),
        Err(e) => Err(ExtractError::parse(format!("{url}: not JSON ({e})"))),
    }
}

/// ROT13 (letters only), as webcamera.pl hides its stream links.
pub fn rot13(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            'a'..='z' => (((c as u8 - b'a' + 13) % 26) + b'a') as char,
            'A'..='Z' => (((c as u8 - b'A' + 13) % 26) + b'A') as char,
            _ => c,
        })
        .collect()
}

/// `YYYYMMDD` from the date forms these sites print (yt-dlp's `unified_strdate`, the common cases): `19 Nov 2026`,
/// `November 19, 2026`, `2026/11/19 06:11:15`, `2026-11-19`, `19.11.2026`.
pub fn unified_strdate(s: &str) -> Option<String> {
    const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    let s = s.trim();
    let month = |w: &str| {
        let w = w.to_ascii_lowercase();
        MONTHS.iter().position(|m| w.starts_with(m)).map(|i| i as u32 + 1)
    };
    let fmt = |y: u32, m: u32, d: u32| (y > 1900 && (1..=12).contains(&m) && (1..=31).contains(&d)).then(|| format!("{y:04}{m:02}{d:02}"));
    if let Some(c) = rx(r"^(\d{4})[-/.](\d{1,2})[-/.](\d{1,2})").captures(s) {
        return fmt(c[1].parse().ok()?, c[2].parse().ok()?, c[3].parse().ok()?);
    }
    if let Some(c) = rx(r"^(\d{1,2})[-/.](\d{1,2})[-/.](\d{4})").captures(s) {
        return fmt(c[3].parse().ok()?, c[2].parse().ok()?, c[1].parse().ok()?);
    }
    if let Some(c) = rx(r"^(\d{1,2})(?:st|nd|rd|th)?\.?\s+([A-Za-z]+)\.?,?\s+(\d{4})").captures(s) {
        return fmt(c[3].parse().ok()?, month(&c[2])?, c[1].parse().ok()?);
    }
    if let Some(c) = rx(r"^([A-Za-z]+)\.?\s+(\d{1,2})(?:st|nd|rd|th)?,?\s+(\d{4})").captures(s) {
        return fmt(c[3].parse().ok()?, month(&c[1])?, c[2].parse().ok()?);
    }
    None
}

/// Seconds since 1970 of `YYYY/MM/DD HH:MM[:SS]` (or with dashes), read as UTC.
pub fn unified_timestamp(s: &str) -> Option<i64> {
    let c = rx(r"(\d{4})[-/](\d{1,2})[-/](\d{1,2})(?:[ T](\d{1,2}):(\d{2})(?::(\d{2}))?)?").captures(s.trim())?;
    let iso = format!(
        "{}-{:02}-{:02}T{:02}:{}:{}Z",
        &c[1],
        c[2].parse::<u32>().ok()?,
        c[3].parse::<u32>().ok()?,
        c.get(4).map_or(0, |m| m.as_str().parse::<u32>().unwrap_or(0)),
        c.get(5).map_or("00", |m| m.as_str()),
        c.get(6).map_or("00", |m| m.as_str())
    );
    crate::extract::util::unix_from_iso(&iso)
}

/// One source of an HTML5 `<video>` or `<audio>` element (yt-dlp's `_parse_html5_media_entries`).
#[derive(Debug, Clone, PartialEq)]
pub struct Html5Source {
    pub url: String,
    pub mime: Option<String>,
    pub label: Option<String>,
    pub audio: bool,
}

/// The sources of the first `<video>`/`<audio>` element of `html` that has any, resolved against `base`.
pub fn html5_sources(base: &str, html: &str) -> Vec<Html5Source> {
    let re = rx(r"(?is)<(video|audio)\b([^>]*)>(.*?)</(?:video|audio)>");
    for c in re.captures_iter(html) {
        let audio = c[1].eq_ignore_ascii_case("audio");
        let mut out = Vec::new();
        let tag = attrs(&format!("<x {}>", &c[2]));
        if let Some(src) = tag.get("src").filter(|s| !s.trim().is_empty()) {
            out.push(Html5Source { url: crate::extract::util::url_join(base, src), mime: tag.get("type").cloned(), label: None, audio });
        }
        for s in rx(r"(?is)<source\b[^>]*>").find_iter(&c[3]) {
            let a = attrs(s.as_str());
            let Some(src) = a.get("src").filter(|s| !s.trim().is_empty()) else { continue };
            let label = a.get("label").or(a.get("title")).or(a.get("res")).or(a.get("data-res")).or(a.get("size")).cloned();
            out.push(Html5Source { url: crate::extract::util::url_join(base, src), mime: a.get("type").cloned(), label, audio });
        }
        if !out.is_empty() {
            return out;
        }
    }
    Vec::new()
}

/// Formats for HTML5 sources: HLS playlists, DASH manifests and plain files (a height from a `720p`-like label).
pub fn html5_formats(sources: &[Html5Source]) -> Vec<crate::extract::Format> {
    use crate::extract::Format;
    let mut out: Vec<Format> = Vec::new();
    for (i, s) in sources.iter().enumerate() {
        if out.iter().any(|f| f.url == s.url) {
            continue;
        }
        let mime = s.mime.as_deref().unwrap_or("").to_ascii_lowercase();
        let ext = crate::extract::util::url_ext(&s.url).unwrap_or_default();
        let f = if mime.contains("mpegurl") || ext == "m3u8" {
            Format::hls("hls", &s.url)
        } else if mime.contains("dash") || ext == "mpd" {
            Format::dash("dash", &s.url)
        } else {
            let ext = if ext.is_empty() || ext.len() > 4 {
                crate::extract::util::mime_ext(&mime).unwrap_or(if s.audio { "mp3" } else { "mp4" }).to_string()
            } else {
                ext
            };
            let height = s.label.as_deref().and_then(|l| search(l, &[r"(\d{3,4})[pP]?"])).and_then(|h| h.parse().ok());
            let id = s.label.clone().map(|l| l.replace(' ', "_")).unwrap_or_else(|| format!("{ext}-{i}"));
            let mut f = Format::http(&id, &s.url, &ext);
            f.height = height;
            if s.audio {
                f.vcodec = Some("none".into());
            }
            f
        };
        out.push(f);
    }
    out
}

/// A Next.js App Router page's React Server Components payload (`self.__next_f.push([1, "..."])` pieces), decoded
/// and joined (the text yt-dlp's `_search_nextjs_v13_data` reads).
pub fn next_flight(html: &str) -> String {
    rx(r#"self\.__next_f\.push\(\[1,\s*("(?:[^"\\]|\\.)*")\]\)"#)
        .captures_iter(html)
        .filter_map(|c| serde_json::from_str::<String>(&c[1]).ok())
        .collect()
}

/// The `name="value"` hidden `<input>`s of a page (yt-dlp's `_hidden_inputs`).
pub fn hidden_inputs(html: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for m in rx(r"(?i)<input\b[^>]*>").find_iter(html) {
        let a = attrs(m.as_str());
        if !a.get("type").is_some_and(|t| t.eq_ignore_ascii_case("hidden")) {
            continue;
        }
        if let (Some(k), Some(v)) = (a.get("name").or_else(|| a.get("id")), a.get("value")) {
            out.insert(k.clone(), v.clone());
        }
    }
    out
}

/// The meta value (`og:`, `twitter:`, `name=`) for the first of `keys` that has a non-empty one, entities decoded.
pub fn meta_any(html: &str, keys: &[&str]) -> Option<String> {
    crate::extract::util::meta(html, keys).map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// Seconds since 1970, now.
pub fn now_unix() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// Unix seconds of a civil date and time read as UTC.
pub fn civil_unix(y: i64, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> Option<i64> {
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || s > 60 {
        return None;
    }
    let (y, m) = if mo <= 2 { (y - 1, mo as i64 + 9) } else { (y, mo as i64 - 3) };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * m + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some((era * 146097 + doe - 719468) * 86400 + (h * 3600 + mi * 60 + s) as i64)
}

/// A playlist answer.
pub fn playlist(extractor: &str, id: &str, title: Option<String>, page: &str, entries: Vec<Entry>) -> Extracted {
    Extracted::Playlist(Playlist {
        id: id.into(),
        title: title.filter(|t| !t.trim().is_empty()).unwrap_or_else(|| id.into()),
        extractor: extractor.into(),
        webpage_url: page.into(),
        entries,
        ..Default::default()
    })
}

/// A playlist entry that is only a link.
pub fn link(url: &str) -> Entry {
    Entry { url: url.into(), ..Default::default() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn html_helpers() {
        let h = r#"<div class="a main-title b"><span>Hi <div>x</div></span> &amp; you</div><p class="text">t</p>"#;
        assert_eq!(clean_html(&element_by_class(h, "main-title").unwrap()), "Hi x & you");
        assert_eq!(element_by_class(h, "text").as_deref(), Some("t"));
        assert!(element_by_class(h, "main").is_none());
        let a = attrs(r#"<div id="p" data-x='{"a":1}' data-y="a &amp; b">"#);
        assert_eq!(a["data-x"], r#"{"a":1}"#);
        assert_eq!(a["data-y"], "a & b");
        assert_eq!(start_tag_by_id(r#"<b><div class="k" id="player_div_id" data-a="1"></div>"#, "player_div_id").as_deref(), Some(r#"<div class="k" id="player_div_id" data-a="1">"#));
        assert_eq!(js_object_after("App.Player.Init({File: 'a.m3u8', N: 2,});", r"App\.Player\.Init\("), Some(json!({"File": "a.m3u8", "N": 2})));
        assert_eq!(str_to_int("1,050,343"), Some(1050343));
    }

    #[test]
    fn b34_helpers() {
        assert_eq!(rot13("uggcf://n.pbz/k.z3h8"), "https://a.com/x.m3u8");
        assert_eq!(unified_strdate("19 Nov 2026").as_deref(), Some("20261119"));
        assert_eq!(unified_strdate("June 11, 2020").as_deref(), Some("20200611"));
        assert_eq!(unified_strdate("2009/09/01 06:11:15").as_deref(), Some("20090901"));
        assert_eq!(unified_strdate("11.06.2020").as_deref(), Some("20200611"));
        assert_eq!(unified_timestamp("2009/09/01 06:11:15"), Some(1251785475));
        let h = r#"<video poster="p.jpg"><source src="/v/a.mp4" type="video/mp4" label="720p"><source src="https://x/b.m3u8" type="application/x-mpegURL"></video>"#;
        let s = html5_sources("https://site.com/page", h);
        assert_eq!(s.len(), 2);
        assert_eq!(s[0].url, "https://site.com/v/a.mp4");
        let f = html5_formats(&s);
        assert_eq!(f[0].height, Some(720));
        assert_eq!(f[1].protocol, crate::extract::Protocol::M3u8);
    }

    #[test]
    fn b39_helpers() {
        let h = r#"<script>self.__next_f.push([1,"a\"b"])</script><script>self.__next_f.push([1, "c"])</script>"#;
        assert_eq!(next_flight(h), "a\"bc");
        let hi = hidden_inputs(r#"<input type="hidden" name="title" value="A &amp; B"><input type="text" name="q" value="x">"#);
        assert_eq!(hi.get("title").map(String::as_str), Some("A & B"));
        assert!(!hi.contains_key("q"));
        assert_eq!(civil_unix(2023, 5, 16, 19, 0, 0), Some(1684263600));
        assert_eq!(civil_unix(1970, 1, 1, 0, 0, 0), Some(0));
    }
}
