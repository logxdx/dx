//! Small helpers every extractor uses: meta tags, JSON embedded in pages, durations, URL joins.

use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).expect("valid regex"))
}

/// Decodes the HTML entities found in attribute values and titles.
pub fn html_unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    static RE: OnceLock<Regex> = OnceLock::new();
    re(&RE, r"&(#x[0-9a-fA-F]+|#[0-9]+|[a-zA-Z]+);")
        .replace_all(s, |c: &regex::Captures| {
            let e = &c[1];
            let ch = if let Some(h) = e.strip_prefix("#x").or_else(|| e.strip_prefix("#X")) {
                u32::from_str_radix(h, 16).ok().and_then(char::from_u32)
            } else if let Some(d) = e.strip_prefix('#') {
                d.parse::<u32>().ok().and_then(char::from_u32)
            } else {
                match e {
                    "amp" => Some('&'),
                    "lt" => Some('<'),
                    "gt" => Some('>'),
                    "quot" => Some('"'),
                    "apos" => Some('\''),
                    "nbsp" => Some('\u{a0}'),
                    _ => None,
                }
            };
            ch.map(|c| c.to_string()).unwrap_or_else(|| c[0].to_string())
        })
        .into_owned()
}

/// Every `<meta>` tag as (key, content), where key is its `property`, `name` or `itemprop`, lowercased.
pub fn meta_tags(html: &str) -> Vec<(String, String)> {
    static TAG: OnceLock<Regex> = OnceLock::new();
    static ATTR: OnceLock<Regex> = OnceLock::new();
    let tag = re(&TAG, r"(?is)<meta\s[^>]*>");
    let attr = re(&ATTR, r#"(?is)([a-z:_-]+)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>"']+))"#);
    tag.find_iter(html)
        .filter_map(|m| {
            let mut key = None;
            let mut content = None;
            for c in attr.captures_iter(m.as_str()) {
                let name = c[1].to_ascii_lowercase();
                let val = c.get(2).or(c.get(3)).or(c.get(4)).map(|v| v.as_str()).unwrap_or("");
                match name.as_str() {
                    "property" | "name" | "itemprop" if key.is_none() => key = Some(val.to_ascii_lowercase()),
                    "content" => content = Some(html_unescape(val)),
                    _ => {}
                }
            }
            Some((key?, content?))
        })
        .collect()
}

/// The first meta tag whose key is one of `keys`, in the order of `keys`.
pub fn meta(html: &str, keys: &[&str]) -> Option<String> {
    let tags = meta_tags(html);
    keys.iter()
        .find_map(|k| tags.iter().find(|(tk, v)| tk == k && !v.trim().is_empty()).map(|(_, v)| v.clone()))
}

/// The page's `<title>`.
pub fn html_title(html: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    re(&RE, r"(?is)<title[^>]*>(.*?)</title>")
        .captures(html)
        .map(|c| html_unescape(c[1].trim()))
        .filter(|t| !t.is_empty())
}

/// The JSON value (object or array) that starts right after the first match of `marker` in `text`, read with a
/// string-aware bracket counter, so `var x = {...};` style blobs parse without a JS engine.
pub fn json_after(text: &str, marker: &str) -> Option<Value> {
    let start = text.find(marker)? + marker.len();
    json_at(text, start)
}

/// Like [`json_after`], with a regex marker.
pub fn json_after_re(text: &str, marker: &Regex) -> Option<Value> {
    let m = marker.find(text)?;
    json_at(text, m.end())
}

/// Reads the balanced JSON object or array that begins at the first `{` or `[` at or after `from`.
pub fn json_at(text: &str, from: usize) -> Option<Value> {
    let bytes = text.as_bytes();
    let mut i = from;
    while i < bytes.len() && bytes[i] != b'{' && bytes[i] != b'[' {
        if !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' && bytes[i] != b':' && bytes[i] != b'(' {
            return None;
        }
        i += 1;
    }
    let end = balanced_end(bytes, i)?;
    serde_json::from_str(&text[i..end]).ok()
}

/// The index just past the bracket that closes the one at `start`.
fn balanced_end(b: &[u8], start: usize) -> Option<usize> {
    let mut depth = 0i32;
    let mut in_str = false;
    let mut quote = b'"';
    let mut i = start;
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
                b'"' | b'\'' => {
                    in_str = true;
                    quote = c;
                }
                b'{' | b'[' => depth += 1,
                b'}' | b']' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(i + 1);
                    }
                }
                _ => {}
            }
        }
        i += 1;
    }
    None
}

/// Every `<script type="application/ld+json">` block, flattened (arrays and `@graph` unpacked).
pub fn json_ld(html: &str) -> Vec<Value> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let mut out = Vec::new();
    for c in re(&RE, r#"(?is)<script[^>]+type\s*=\s*["']application/ld\+json["'][^>]*>(.*?)</script>"#).captures_iter(html) {
        if let Ok(v) = serde_json::from_str::<Value>(c[1].trim()) {
            flatten_ld(v, &mut out);
        }
    }
    out
}

fn flatten_ld(v: Value, out: &mut Vec<Value>) {
    match v {
        Value::Array(a) => a.into_iter().for_each(|x| flatten_ld(x, out)),
        Value::Object(mut m) => {
            if let Some(g) = m.remove("@graph") {
                flatten_ld(g, out);
            }
            out.push(Value::Object(m));
        }
        _ => {}
    }
}

/// Walks a JSON path of object keys and array indexes given as strings ("0", "1").
pub fn jpath<'a>(v: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let mut cur = v;
    for p in path {
        cur = match cur {
            Value::Object(m) => m.get(*p)?,
            Value::Array(a) => a.get(p.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(cur)
}

pub fn jstr(v: &Value, path: &[&str]) -> Option<String> {
    match jpath(v, path)? {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

pub fn jnum(v: &Value, path: &[&str]) -> Option<f64> {
    match jpath(v, path)? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

pub fn ju64(v: &Value, path: &[&str]) -> Option<u64> {
    jnum(v, path).filter(|n| *n >= 0.0).map(|n| n as u64)
}

/// Every object anywhere inside `v` that has key `key` (depth-first, document order).
pub fn find_objects_with<'a>(v: &'a Value, key: &str, out: &mut Vec<&'a Value>) {
    match v {
        Value::Object(m) => {
            if m.contains_key(key) {
                out.push(v);
            }
            for x in m.values() {
                find_objects_with(x, key, out);
            }
        }
        Value::Array(a) => a.iter().for_each(|x| find_objects_with(x, key, out)),
        _ => {}
    }
}

/// The values of every `key` anywhere inside `v`.
pub fn find_values<'a>(v: &'a Value, key: &str, out: &mut Vec<&'a Value>) {
    match v {
        Value::Object(m) => {
            for (k, x) in m {
                if k == key {
                    out.push(x);
                }
                find_values(x, key, out);
            }
        }
        Value::Array(a) => a.iter().for_each(|x| find_values(x, key, out)),
        _ => {}
    }
}

/// Seconds from `PT1H2M3.5S`, `1:02:03`, `62`, or `62.5`.
pub fn parse_duration(s: &str) -> Option<f64> {
    let s = s.trim();
    if let Some(iso) = s.strip_prefix("PT").or_else(|| s.strip_prefix("pt")) {
        static RE: OnceLock<Regex> = OnceLock::new();
        let c = re(&RE, r"(?i)^(?:(\d+(?:\.\d+)?)H)?(?:(\d+(?:\.\d+)?)M)?(?:(\d+(?:\.\d+)?)S)?$").captures(iso)?;
        let g = |i| c.get(i).and_then(|m: regex::Match| m.as_str().parse::<f64>().ok()).unwrap_or(0.0);
        return Some(g(1) * 3600.0 + g(2) * 60.0 + g(3));
    }
    if s.contains(':') {
        let mut total = 0.0;
        for part in s.split(':') {
            total = total * 60.0 + part.trim().parse::<f64>().ok()?;
        }
        return Some(total);
    }
    s.parse().ok()
}

/// `YYYYMMDD` from an ISO-8601 date or date-time.
/// Chapters from timestamps listed in a description, one per line (`0:00 Intro`, `1:02:03 - Part two`,
/// `[12:30] Outro`), as YouTube and yt-dlp read them: at least two, the first at 0:00, each later than the one before
/// and inside the duration. Anything else gives none.
pub fn chapters_from_description(desc: &str, duration: Option<f64>) -> Vec<super::Chapter> {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"^\s*[\[(]?((?:\d{1,2}:)?\d{1,2}:\d{2})[\])]?\s*(?:[-–—:|.)]\s*)?(.+?)\s*$").expect("chapter pattern")
    });
    let mut found: Vec<(f64, String)> = Vec::new();
    for line in desc.lines() {
        let Some(c) = re.captures(line) else { continue };
        let mut secs = 0f64;
        for part in c[1].split(':') {
            secs = secs * 60.0 + part.parse::<f64>().unwrap_or(0.0);
        }
        let title = c[2].trim_matches(|ch: char| ch == '-' || ch == '|' || ch.is_whitespace()).to_string();
        if title.is_empty() {
            continue;
        }
        found.push((secs, title));
    }
    if found.len() < 2 || found[0].0 != 0.0 || found.windows(2).any(|w| w[1].0 <= w[0].0) {
        return Vec::new();
    }
    if let Some(d) = duration {
        if found.iter().any(|(s, _)| *s >= d) {
            return Vec::new();
        }
    }
    let end = duration.unwrap_or(found.last().map(|f| f.0).unwrap_or(0.0));
    (0..found.len())
        .map(|i| super::Chapter { start_time: found[i].0, end_time: found.get(i + 1).map(|n| n.0).unwrap_or(end), title: found[i].1.clone() })
        .collect()
}

pub fn date_from_iso(s: &str) -> Option<String> {
    let d: String = s.chars().take(10).filter(|c| c.is_ascii_digit()).collect();
    (d.len() == 8).then_some(d)
}

/// `YYYYMMDD` (UTC) from a Unix timestamp.
pub fn date_from_unix(ts: i64) -> String {
    // Civil-from-days (Howard Hinnant), no chrono needed.
    let z = ts.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}{m:02}{d:02}")
}

/// Resolves `href` against `base`.
pub fn url_join(base: &str, href: &str) -> String {
    let href = html_unescape(href.trim());
    if href.starts_with("//") {
        let scheme = base.split(':').next().unwrap_or("https");
        return format!("{scheme}:{href}");
    }
    url::Url::parse(base)
        .and_then(|b| b.join(&href))
        .map(|u| u.to_string())
        .unwrap_or(href)
}

/// A query parameter of `url`.
pub fn query_param(url: &str, name: &str) -> Option<String> {
    url::Url::parse(url).ok()?.query_pairs().find(|(k, _)| k == name).map(|(_, v)| v.into_owned())
}

/// The host of `url`, lowercased, without `www.` or `m.`.
pub fn host(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
        .map(|h| h.trim_start_matches("www.").trim_start_matches("m.").to_string())
        .unwrap_or_default()
}

/// The extension a URL path ends in, lowercased (`mp4` for `.../a.mp4?x=1`).
pub fn url_ext(url: &str) -> Option<String> {
    let path = url::Url::parse(url).ok().map(|u| u.path().to_string()).unwrap_or_else(|| url.to_string());
    let last = path.rsplit('/').next()?;
    let (_, ext) = last.rsplit_once('.')?;
    let ext = ext.to_ascii_lowercase();
    (!ext.is_empty() && ext.len() <= 5 && ext.chars().all(|c| c.is_ascii_alphanumeric())).then_some(ext)
}

/// The extension for a MIME type such as `video/mp4; codecs="avc1"`.
pub fn mime_ext(mime: &str) -> Option<&'static str> {
    let base = mime.split(';').next()?.trim().to_ascii_lowercase();
    Some(match base.as_str() {
        "video/mp4" => "mp4",
        "audio/mp4" | "audio/x-m4a" | "audio/m4a" => "m4a",
        "video/webm" => "webm",
        "audio/webm" => "webm",
        "audio/mpeg" | "audio/mp3" => "mp3",
        "audio/ogg" => "ogg",
        "video/ogg" => "ogv",
        "audio/aac" => "aac",
        "audio/flac" | "audio/x-flac" => "flac",
        "audio/wav" | "audio/x-wav" => "wav",
        "video/quicktime" => "mov",
        "video/x-matroska" => "mkv",
        "video/x-flv" => "flv",
        "video/mp2t" => "ts",
        "application/x-mpegurl" | "application/vnd.apple.mpegurl" | "audio/mpegurl" => "m3u8",
        "application/dash+xml" => "mpd",
        "image/jpeg" => "jpg",
        "image/png" => "png",
        "image/webp" => "webp",
        "image/gif" => "gif",
        _ => return None,
    })
}

/// `codecs="..."` from a MIME type, as (vcodec, acodec) guesses.
pub fn codecs_from_mime(mime: &str) -> (Option<String>, Option<String>) {
    let Some(start) = mime.find("codecs=") else { return (None, None) };
    let list = mime[start + 7..].trim_matches(|c| c == '"' || c == '\'' || c == ' ');
    split_codecs(list)
}

/// Splits an RFC 6381 codec list into (vcodec, acodec); a missing kind is `"none"` when the list is not empty.
pub fn split_codecs(list: &str) -> (Option<String>, Option<String>) {
    let mut v = None;
    let mut a = None;
    for c in list.split(',').map(|c| c.trim().trim_matches('"')).filter(|c| !c.is_empty()) {
        let k = c.split('.').next().unwrap_or("").to_ascii_lowercase();
        let is_audio = matches!(k.as_str(), "mp4a" | "opus" | "vorbis" | "flac" | "ac-3" | "ec-3" | "mp3" | "alac" | "dtsc");
        if is_audio {
            a.get_or_insert_with(|| c.to_string());
        } else {
            v.get_or_insert_with(|| c.to_string());
        }
    }
    if v.is_none() && a.is_none() {
        return (None, None);
    }
    (Some(v.unwrap_or_else(|| "none".into())), Some(a.unwrap_or_else(|| "none".into())))
}

/// A string usable as a file name on Linux, macOS and Windows: no path separators or reserved characters, no
/// trailing dots or spaces, at most 200 bytes.
pub fn sanitize_filename(s: &str) -> String {
    let mut out: String = s
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    out = out.trim().trim_end_matches(['.', ' ']).to_string();
    if out.is_empty() {
        out = "_".into();
    }
    while out.len() > 200 {
        out.pop();
    }
    out
}

/// yt-dlp's `sanitize_filename(restricted=True)` (`--restrict-filenames`): ASCII only, accented letters spelled
/// without their accents, no spaces, `&` or other characters shells care about (each becomes `_`), `:` as `_-`.
/// (yt-dlp also applies Unicode NFKC first; dx leaves that out, so full-width look-alikes become `_`.)
pub fn sanitize_filename_restricted(s: &str) -> String {
    const ACCENTS: &str = "ÂÃÄÀÁÅÆÇÈÉÊËÌÍÎÏÐÑÒÓÔÕÖŐØŒÙÚÛÜŰÝÞßàáâãäåæçèéêëìíîïðñòóôõöőøœùúûüűýþÿ";
    const PLAIN: [&str; 68] = [
        "A", "A", "A", "A", "A", "A", "AE", "C", "E", "E", "E", "E", "I", "I", "I", "I", "D", "N", "O", "O", "O", "O", "O", "O", "O", "OE",
        "U", "U", "U", "U", "U", "Y", "TH", "ss", "a", "a", "a", "a", "a", "a", "ae", "c", "e", "e", "e", "e", "i", "i", "i", "i", "o", "n",
        "o", "o", "o", "o", "o", "o", "o", "oe", "u", "u", "u", "u", "u", "y", "th", "y",
    ];
    if s.is_empty() {
        return String::new();
    }
    // `12:34` timestamps keep their digits apart: `12_34`.
    let mut text = String::with_capacity(s.len());
    let chars: Vec<char> = s.chars().collect();
    for (i, c) in chars.iter().enumerate() {
        let digit_around = i > 0 && chars[i - 1].is_ascii_digit() && chars.get(i + 1).is_some_and(|n| n.is_ascii_digit());
        text.push(if *c == ':' && digit_around { '_' } else { *c });
    }
    // (text, is a substitute) pieces, so repeated and edge substitutes can go as yt-dlp's do.
    let mut parts: Vec<(String, bool)> = Vec::new();
    for c in text.chars() {
        if let Some(i) = ACCENTS.chars().position(|a| a == c) {
            parts.push((PLAIN.get(i).copied().unwrap_or("_").to_string(), false));
            continue;
        }
        match c {
            '?' | '"' => {}
            c if (c as u32) < 32 || c as u32 == 127 => {}
            ':' => {
                parts.push(("_".into(), true));
                parts.push(("-".into(), true));
            }
            '\\' | '/' | '|' | '*' | '<' | '>' => parts.push(("_".into(), true)),
            c if "!&'()[]{}$;`^,#".contains(c) || c.is_whitespace() || (c as u32) > 127 => parts.push(("_".into(), true)),
            c => parts.push((c.to_string(), false)),
        }
    }
    parts.dedup_by(|b, a| a.1 && b.1 && a.0 == b.0);
    let edge = |p: &(String, bool)| p.1 || matches!(p.0.as_str(), " " | "_" | "-");
    if parts.first().is_some_and(|p| p.1) {
        while parts.first().is_some_and(edge) {
            parts.remove(0);
        }
    }
    if parts.last().is_some_and(|p| p.1) {
        while parts.last().is_some_and(edge) {
            parts.pop();
        }
    }
    let mut out: String = parts.into_iter().map(|p| p.0).collect();
    while out.contains("__") {
        out = out.replace("__", "_");
    }
    let mut out = out.trim_matches('_').to_string();
    if let Some(r) = out.strip_prefix("-_") {
        out = r.to_string();
    }
    if let Some(r) = out.strip_prefix('-') {
        out = format!("_{r}");
    }
    let out = out.trim_start_matches('.').to_string();
    if out.is_empty() {
        "_".into()
    } else {
        out
    }
}

/// yt-dlp's `--windows-filenames`: each part of a relative path with `<>:"|\?*` and a trailing dot or space
/// replaced by `#`, so the name is valid on Windows too.
pub fn windows_path(p: &str) -> String {
    let root = if p.starts_with('/') { "/" } else { "" };
    let parts: Vec<String> = p
        .split('/')
        .filter(|x| !x.is_empty() && *x != ".")
        .map(|part| {
            let mut s: String = part.chars().map(|c| if "<>:\"|\\?*".contains(c) { '#' } else { c }).collect();
            if s.ends_with(['.', ' ']) && part != ".." {
                s.pop();
                s.push('#');
            }
            s
        })
        .collect();
    format!("{root}{}", parts.join("/"))
}

/// yt-dlp's `--trim-filenames N`: the file name cut to N characters, its extension kept.
pub fn trim_filename(name: &str, n: usize) -> String {
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() && e.len() <= 6 => (s, Some(e)),
        _ => (name, None),
    };
    let stem: String = stem.chars().take(n).collect();
    match ext {
        Some(e) => format!("{stem}.{e}"),
        None => stem,
    }
}

/// Percent-encodes `s` for a query string value.
pub fn enc(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

/// `//host/x` as `https://host/x`; other links unchanged.
pub fn abs_url(u: &str) -> String {
    if u.starts_with("//") {
        format!("https:{u}")
    } else {
        u.to_string()
    }
}

/// `Regex::new` with the compiled pattern kept: helpers that take their pattern as an argument (and the link matchers
/// that call them on every `claims`) compile each one once instead of on every call. A clone shares the compiled
/// program. Patterns built from page data could pile up, so the cache starts over past 4096 of them.
pub fn regex_cached(pat: &str) -> std::result::Result<Regex, regex::Error> {
    static CACHE: OnceLock<std::sync::Mutex<std::collections::HashMap<String, Regex>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    if let Some(r) = cache.lock().ok().and_then(|c| c.get(pat).cloned()) {
        return Ok(r);
    }
    let r = Regex::new(pat)?;
    if let Ok(mut c) = cache.lock() {
        if c.len() >= 4096 {
            c.clear();
        }
        c.insert(pat.to_string(), r.clone());
    }
    Ok(r)
}

/// The bytes of a `data:[<type>][;base64],<data>` link (RFC 2397); None for any other link. An extractor uses one
/// for content it builds itself (ADN's decrypted subtitles), which is read here instead of being requested.
pub fn data_url(url: &str) -> Option<Vec<u8>> {
    let rest = url.strip_prefix("data:")?;
    let (meta, data) = rest.split_once(',')?;
    if meta.split(';').any(|p| p.eq_ignore_ascii_case("base64")) {
        base64_decode(data)
    } else {
        Some(percent_decode_bytes(data))
    }
}

fn percent_decode_bytes(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Some(v) = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

#[cfg(test)]
mod data_url_tests {
    #[test]
    fn data_links_decode() {
        assert_eq!(super::data_url("data:text/vtt;base64,V0VCVlRU").as_deref(), Some(&b"WEBVTT"[..]));
        assert_eq!(super::data_url("data:text/plain,a%20b%2Cc").as_deref(), Some(&b"a b,c"[..]));
        assert_eq!(super::data_url("data:,").as_deref(), Some(&b""[..]));
        assert!(super::data_url("https://x/a.vtt").is_none());
    }
}

/// Standard or URL-safe base64, padding optional; None on a character outside the alphabet.
pub fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in s.bytes().filter(|c| !c.is_ascii_whitespace() && *c != b'=') {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        } as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

const SMUGGLE: &str = "#dx-referer=";

/// `url` carrying the page that embeds it (in the fragment), for players that only play on the embedding site.
pub fn smuggle_referer(url: &str, referer: &str) -> String {
    let base = url.split('#').next().unwrap_or(url);
    format!("{base}{SMUGGLE}{}", enc(referer))
}

/// The link without smuggled data, and the embedding page if one was smuggled in.
pub fn unsmuggle_referer(url: &str) -> (String, Option<String>) {
    match url.split_once(SMUGGLE) {
        Some((base, r)) => {
            let r = url::form_urlencoded::parse(format!("r={r}").as_bytes()).next().map(|(_, v)| v.into_owned());
            (base.to_string(), r.filter(|r| r.starts_with("http")))
        }
        None => (url.to_string(), None),
    }
}

/// The `scheme://host/` of `url` (an Origin or a bare Referer).
pub fn origin(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    Some(format!("{}://{}", u.scheme(), u.host_str()?))
}

/// The path segments of `url` (empty ones dropped).
pub fn path_parts(url: &str) -> Vec<String> {
    url::Url::parse(url)
        .ok()
        .map(|u| u.path().split('/').filter(|s| !s.is_empty()).map(str::to_string).collect())
        .unwrap_or_default()
}

/// The first line of a post's text, cut to `max` characters, as a title.
pub fn title_from_text(text: &str, max: usize) -> Option<String> {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty())?;
    let mut t: String = line.chars().take(max).collect();
    if line.chars().count() > max {
        t.push('…');
    }
    Some(t)
}

/// Seconds since 1970 of an RFC 3339 / ISO 8601 time (`2024-09-04T17:00:00.000Z`, `...+02:00`, `2024-09-04`).
pub fn unix_from_iso(s: &str) -> Option<i64> {
    let s = s.trim();
    let (date, rest) = s.split_at(s.find(['T', ' ']).unwrap_or(s.len()));
    let mut d = date.split('-').map(|x| x.parse::<i64>().ok());
    let (y, m, day) = (d.next()??, d.next()??, d.next()??);
    let rest = rest.get(1..).unwrap_or("");
    let time: String = rest.chars().take_while(|c| c.is_ascii_digit() || *c == ':').collect();
    let mut t = time.split(':').map(|x| x.parse::<i64>().unwrap_or(0));
    let (hh, mm, ss) = (t.next().unwrap_or(0), t.next().unwrap_or(0), t.next().unwrap_or(0));
    let tail = rest[time.len()..].trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    let offset = match tail.chars().next() {
        Some(sign @ ('+' | '-')) => {
            let mut o = tail[1..].split(':').map(|x| x.parse::<i64>().unwrap_or(0));
            let secs = o.next().unwrap_or(0) * 3600 + o.next().unwrap_or(0) * 60;
            if sign == '+' {
                secs
            } else {
                -secs
            }
        }
        _ => 0,
    };
    // Days from the civil date (Howard Hinnant's algorithm).
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = if y2 >= 0 { y2 } else { y2 - 399 } / 400;
    let yoe = y2 - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(days * 86400 + hh * 3600 + mm * 60 + ss - offset)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn chapters_in_descriptions() {
        let d = "Intro text\n0:00 Intro\n1:30 - The middle part\n[12:05] Outro\nlinks: https://x.y/1:23";
        let c = chapters_from_description(d, Some(800.0));
        let got: Vec<(f64, f64, &str)> = c.iter().map(|c| (c.start_time, c.end_time, c.title.as_str())).collect();
        assert_eq!(got, vec![(0.0, 90.0, "Intro"), (90.0, 725.0, "The middle part"), (725.0, 800.0, "Outro")]);
        assert_eq!(chapters_from_description("1:00:00 Hour\n0:00 Start", Some(4000.0)).len(), 0, "out of order");
        assert_eq!(chapters_from_description("0:30 Late start\n1:00 Next", None).len(), 0, "first not at 0:00");
        assert_eq!(chapters_from_description("0:00 Only one", None).len(), 0);
        assert_eq!(chapters_from_description("0:00 A\n9:00 Past the end", Some(300.0)).len(), 0);
        let long = chapters_from_description("0:00 A\n1:02:03 B", Some(4000.0));
        assert_eq!(long[1].start_time, 3723.0);
    }

    #[test]
    fn iso_times_and_small_helpers() {
        assert_eq!(unix_from_iso("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(unix_from_iso("2024-09-04T17:00:00.000Z"), Some(1725469200));
        assert_eq!(unix_from_iso("2024-09-04T19:00:00+02:00"), Some(1725469200));
        assert_eq!(unix_from_iso("2000-03-01"), Some(951868800));
        assert_eq!(abs_url("//a.b/c"), "https://a.b/c");
        assert_eq!(path_parts("https://x.y/a//b/?q"), vec!["a", "b"]);
        assert_eq!(title_from_text("\n hello world \nmore", 5).as_deref(), Some("hello…"));
        assert_eq!(enc("a b&c"), "a+b%26c");
        let s = smuggle_referer("https://player.vimeo.com/video/1?h=2#t=3", "https://blog.example/p?a=1&b=2");
        assert_eq!(
            unsmuggle_referer(&s),
            ("https://player.vimeo.com/video/1?h=2".to_string(), Some("https://blog.example/p?a=1&b=2".to_string()))
        );
        assert_eq!(unsmuggle_referer("https://a/b#x"), ("https://a/b#x".to_string(), None));
        assert_eq!(origin("https://a.b:8/c?d").as_deref(), Some("https://a.b"));
        assert_eq!(base64_decode("aGVsbG8gd29ybGQ=").as_deref(), Some(&b"hello world"[..]));
        assert_eq!(base64_decode("_-8").as_deref(), Some(&[0xff, 0xef][..]));
    }

    #[test]
    fn meta_and_title() {
        let h = r#"<html><head><title>A &amp; B</title><meta property="og:title" content="Hello &quot;x&quot;"><meta content='v.mp4' name="twitter:player:stream"/></head>"#;
        assert_eq!(meta(h, &["og:title"]).as_deref(), Some("Hello \"x\""));
        assert_eq!(meta(h, &["og:video", "twitter:player:stream"]).as_deref(), Some("v.mp4"));
        assert_eq!(html_title(h).as_deref(), Some("A & B"));
    }

    #[test]
    fn json_inside_script() {
        let t = r#"<script>var ytInitialData = {"a":[1,{"b":"}x{"}],"c":"it's"};</script>"#;
        assert_eq!(json_after(t, "ytInitialData"), Some(json!({"a":[1,{"b":"}x{"}],"c":"it's"})));
        assert_eq!(json_after(t, "nope"), None);
    }

    #[test]
    fn durations_and_dates() {
        assert_eq!(parse_duration("PT1H2M3S"), Some(3723.0));
        assert_eq!(parse_duration("1:02:03"), Some(3723.0));
        assert_eq!(parse_duration("4:05"), Some(245.0));
        assert_eq!(parse_duration("12.5"), Some(12.5));
        assert_eq!(date_from_iso("2024-03-09T10:00:00Z").as_deref(), Some("20240309"));
        assert_eq!(date_from_unix(0), "19700101");
        assert_eq!(date_from_unix(1_709_980_800), "20240309");
    }

    #[test]
    fn urls_and_codecs() {
        assert_eq!(url_join("https://a.com/x/y.html", "../z.m3u8"), "https://a.com/z.m3u8");
        assert_eq!(url_join("https://a.com/x", "//cdn.b/v.mp4"), "https://cdn.b/v.mp4");
        assert_eq!(url_ext("https://a/b/c.MP4?x=1").as_deref(), Some("mp4"));
        assert_eq!(host("https://www.YouTube.com/watch"), "youtube.com");
        assert_eq!(
            codecs_from_mime(r#"video/mp4; codecs="avc1.4D401F, mp4a.40.2""#),
            (Some("avc1.4D401F".into()), Some("mp4a.40.2".into()))
        );
        assert_eq!(split_codecs("opus"), (Some("none".into()), Some("opus".into())));
        assert_eq!(sanitize_filename("a/b: c?. "), "a_b_ c_");
    }
}
