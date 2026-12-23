//! Helpers the batch-32 sites share, copied from batches 08 (JavaScript literals, Next.js data, crypto and random
//! helpers) and 29 (HTML helpers, lenient requests, `<video>` parsing, the `#dx-item=` convention), plus a few of
//! this batch's own at the end.

#![allow(dead_code)]

use crate::extract::util::{url_ext, url_join};
use crate::extract::{ExtractError, Format, Http, Result, Subtitle};
use std::collections::BTreeMap;
use std::sync::OnceLock;
use crate::extract::util::{html_unescape, json_at};
use regex::Regex;
use serde_json::Value;

/// The first capture group of the first pattern in `pats` that matches `text`.
pub fn search(text: &str, pats: &[&str]) -> Option<String> {
    pats.iter().find_map(|p| Regex::new(p).ok()?.captures(text).and_then(|c| c.get(1)).map(|m| m.as_str().to_string()))
}

/// Like [`search`], HTML entities decoded and trimmed.
pub fn search_html(text: &str, pats: &[&str]) -> Option<String> {
    search(text, pats).map(|s| html_unescape(s.trim())).filter(|s| !s.is_empty())
}

/// Does `re` match `s`?
pub fn is_match(re: &str, s: &str) -> bool {
    Regex::new(re).map(|r| r.is_match(s)).unwrap_or(false)
}

/// The named group `group` (or else the first group) of `re` in `s`.
pub fn cap(re: &str, s: &str, group: &str) -> Option<String> {
    let c = Regex::new(re).ok()?.captures(s)?;
    c.name(group).or_else(|| c.get(1)).map(|m| m.as_str().to_string())
}

/// The `__NEXT_DATA__` JSON of a Next.js page.
pub fn next_data(html: &str) -> Option<Value> {
    let m = Regex::new(r#"<script[^>]+id=["']__NEXT_DATA__["'][^>]*>"#).ok()?.find(html)?;
    json_at(html, m.end())
}

/// The JavaScript object or array literal that starts right after the first match of `marker` (a regex), read as JSON:
/// first as is, then through [`js_to_json`] (unquoted keys, single quotes, `undefined`, trailing commas).
pub fn js_after(text: &str, marker: &str) -> Option<Value> {
    let m = Regex::new(marker).ok()?.find(text)?;
    if let Some(v) = json_at(text, m.end()) {
        return Some(v);
    }
    let rest = &text[m.end()..];
    let start = rest.find(['{', '['])?;
    if !rest[..start].trim().is_empty() {
        return None;
    }
    let block = balanced(&rest[start..])?;
    serde_json::from_str(&js_to_json(block)).ok()
}

/// The balanced `{...}` or `[...]` at the start of `s` (string literals of either quote skipped).
fn balanced(s: &str) -> Option<&str> {
    let b = s.as_bytes();
    let (mut depth, mut i) = (0i32, 0usize);
    let mut quote: Option<u8> = None;
    while i < b.len() {
        let c = b[i];
        match quote {
            Some(q) => {
                if c == b'\\' {
                    i += 1;
                } else if c == q {
                    quote = None;
                }
            }
            None => match c {
                b'"' | b'\'' | b'`' => quote = Some(c),
                b'{' | b'[' => depth += 1,
                b'}' | b']' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(&s[..=i]);
                    }
                }
                _ => {}
            },
        }
        i += 1;
    }
    None
}
/// A JavaScript object literal as JSON, the common cases yt-dlp's `js_to_json` covers: single-quoted and template
/// strings, unquoted keys, `undefined`/`void 0`/`NaN` as null, `!0`/`!1`, hex numbers and trailing commas.
pub fn js_to_json(js: &str) -> String {
    let c: Vec<char> = js.chars().collect();
    let mut out = String::with_capacity(js.len() + 16);
    let mut i = 0;
    while i < c.len() {
        let ch = c[i];
        if ch == '"' || ch == '\'' || ch == '`' {
            // A string: re-emitted with double quotes and JSON escapes.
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
        if ch == ',' {
            // A trailing comma before a closing bracket is dropped.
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
            let is_key = j < c.len() && c[j] == ':';
            if is_key {
                out.push('"');
                out.push_str(&word);
                out.push('"');
            } else {
                match word.as_str() {
                    "true" | "false" | "null" => out.push_str(&word),
                    "void" => {
                        // `void 0`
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
            // A number key (`1: x`) must be quoted too.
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


/// The MD5 of `s` as lowercase hex.
pub fn md5_hex(s: &[u8]) -> String {
    use md5::{Digest, Md5};
    Md5::digest(s).iter().map(|b| format!("{b:02x}")).collect()
}

/// Seconds since 1970, now.
pub fn now_secs() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// Milliseconds since 1970, now.
pub fn now_millis() -> u128 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)
}

/// A pseudo-random number (time and a counter mixed through splitmix64): ids the web players make up per request.
pub fn rand_u64() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static CTR: AtomicU64 = AtomicU64::new(0);
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0);
    let mut z = t ^ CTR.fetch_add(0x9e37_79b9_7f4a_7c15, Ordering::Relaxed).wrapping_add(std::process::id() as u64);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// `n` random characters from `alphabet`.
pub fn rand_str(alphabet: &str, n: usize) -> String {
    let a: Vec<char> = alphabet.chars().collect();
    (0..n).map(|_| a[(rand_u64() % a.len() as u64) as usize]).collect()
}

/// The value of cookie `name` that `--cookies` holds for `url` (never logged).
pub fn cookie(http: &crate::extract::Http, url: &str, name: &str) -> Option<String> {
    http.cookie_header(url)?
        .split("; ")
        .find_map(|kv| kv.split_once('=').filter(|(k, _)| *k == name).map(|(_, v)| v.to_string()))
}
pub fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).expect("valid regex"))
}

/// HTML as plain text: `<br>` and `</p>` become line breaks, tags go, entities are decoded, blank lines dropped.
pub fn clean_html(s: &str) -> String {
    static BR: OnceLock<Regex> = OnceLock::new();
    static TAG: OnceLock<Regex> = OnceLock::new();
    let s = re(&BR, r"(?i)<br\s*/?>|</p>").replace_all(s, "\n");
    let t = html_unescape(&re(&TAG, r"<[^>]+>").replace_all(&s, ""));
    t.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join("\n")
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

/// Base64 of `data`, padded: the standard alphabet, or the URL-safe one (`-_`) when `url_safe`.
pub fn base64_encode(data: &[u8], url_safe: bool) -> String {
    let abc: &[u8] = if url_safe {
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_"
    } else {
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"
    };
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for k in 0..4 {
            if k <= chunk.len() {
                out.push(abc[((n >> (18 - 6 * k)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// `base^exp mod modulus` over big-endian byte strings, the result `len` bytes long (RSA encryption with a public
/// key, as web players do in JavaScript). Schoolbook arithmetic: fine for the 1024/2048-bit keys players ship.
pub fn mod_pow(base: &[u8], exp: &[u8], modulus: &[u8], len: usize) -> Vec<u8> {
    fn limbs(b: &[u8]) -> Vec<u32> {
        let mut v: Vec<u32> = b.rchunks(4).map(|c| c.iter().fold(0u32, |a, x| (a << 8) | u32::from(*x))).collect();
        while v.last() == Some(&0) {
            v.pop();
        }
        v
    }
    fn cmp(a: &[u32], b: &[u32]) -> std::cmp::Ordering {
        let (la, lb) = (a.iter().rposition(|x| *x != 0).map_or(0, |i| i + 1), b.iter().rposition(|x| *x != 0).map_or(0, |i| i + 1));
        if la != lb {
            return la.cmp(&lb);
        }
        for i in (0..la).rev() {
            if a[i] != b[i] {
                return a[i].cmp(&b[i]);
            }
        }
        std::cmp::Ordering::Equal
    }
    fn sub(a: &mut [u32], b: &[u32]) {
        let mut borrow = 0i64;
        for i in 0..a.len() {
            let d = i64::from(a[i]) - i64::from(*b.get(i).unwrap_or(&0)) - borrow;
            if d < 0 {
                a[i] = (d + (1i64 << 32)) as u32;
                borrow = 1;
            } else {
                a[i] = d as u32;
                borrow = 0;
            }
        }
    }
    fn mul(a: &[u32], b: &[u32]) -> Vec<u32> {
        let mut out = vec![0u32; a.len() + b.len() + 1];
        for (i, x) in a.iter().enumerate() {
            let mut carry = 0u64;
            for (j, y) in b.iter().enumerate() {
                let t = u64::from(out[i + j]) + u64::from(*x) * u64::from(*y) + carry;
                out[i + j] = t as u32;
                carry = t >> 32;
            }
            let mut k = i + b.len();
            while carry > 0 {
                let t = u64::from(out[k]) + carry;
                out[k] = t as u32;
                carry = t >> 32;
                k += 1;
            }
        }
        out
    }
    fn rem(a: &[u32], n: &[u32]) -> Vec<u32> {
        let mut r = vec![0u32; n.len() + 1];
        for i in (0..a.len() * 32).rev() {
            // r = r << 1 | bit
            let mut carry = (a[i / 32] >> (i % 32)) & 1;
            for x in r.iter_mut() {
                let nc = *x >> 31;
                *x = (*x << 1) | carry;
                carry = nc;
            }
            if cmp(&r, n) != std::cmp::Ordering::Less {
                sub(&mut r, n);
            }
        }
        r
    }
    let n = limbs(modulus);
    let mut result = vec![1u32];
    let b = rem(&limbs(base), &n);
    for byte in exp {
        for bit in (0..8).rev() {
            result = rem(&mul(&result, &result), &n);
            if (byte >> bit) & 1 == 1 {
                result = rem(&mul(&result, &b), &n);
            }
        }
    }
    let mut out = vec![0u8; len];
    for (i, l) in result.iter().enumerate() {
        for k in 0..4 {
            let pos = i * 4 + k;
            if pos < len {
                out[len - 1 - pos] = (l >> (8 * k)) as u8;
            }
        }
    }
    out
}

/// Bytes from hex (`"7fac"` -> `[0x7f, 0xac]`).
pub fn unhex(s: &str) -> Option<Vec<u8>> {
    (s.len() % 2 == 0).then_some(())?;
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

#[cfg(test)]
mod b32_tests {
    use super::*;

    #[test]
    fn modular_power() {
        // 4^13 mod 497 = 445
        assert_eq!(mod_pow(&[4], &[13], &[0x01, 0xf1], 2), vec![0x01, 0xbd]);
        // A 64-bit case checked with Python: pow(0x1234567890abcdef, 65537, 0xfedcba9876543211)
        let r = mod_pow(&0x1234567890abcdefu64.to_be_bytes(), &[1, 0, 1], &0xfedcba9876543211u64.to_be_bytes(), 8);
        let want = {
            let (b, n) = (0x1234567890abcdefu128, 0xfedcba9876543211u128);
            let mut acc = 1u128;
            let mut base = b % n;
            let mut e = 65537u32;
            while e > 0 {
                if e & 1 == 1 {
                    acc = acc * base % n;
                }
                base = base * base % n;
                e >>= 1;
            }
            acc as u64
        };
        assert_eq!(r, want.to_be_bytes().to_vec());
        assert_eq!(unhex("7fac"), Some(vec![0x7f, 0xac]));
        assert_eq!(base64_encode(b"any carnal pleas", false), "YW55IGNhcm5hbCBwbGVhcw==");
    }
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


/// GET a page, keeping what arrived when the server drops the connection before the body's clean end (servers that
/// close without TLS `close_notify`, which the client reports as an error after the last byte).
pub async fn get_text_truncating(http: &Http, url: &str, headers: &[(&str, &str)]) -> Result<String> {
    let mut rb = http.client().get(url).header("User-Agent", &http.user_agent).header("Accept-Encoding", "identity");
    if let Some(c) = http.cookie_header(url) {
        rb = rb.header("Cookie", c);
    }
    for (k, v) in headers {
        rb = rb.header(*k, *v);
    }
    let mut r = rb.send().await.map_err(|e| ExtractError::new("NETWORK", format!("{url}: {e}")))?;
    let status = r.status().as_u16();
    if status >= 400 {
        return Err(ExtractError::new(if status == 404 { "NOT_FOUND" } else { "HTTP_STATUS" }, format!("{url} answered {status}")));
    }
    let mut body = Vec::new();
    loop {
        match r.chunk().await {
            Ok(Some(c)) => body.extend_from_slice(&c),
            Ok(None) => break,
            Err(e) if body.is_empty() => return Err(ExtractError::new("NETWORK", format!("{url}: {e}"))),
            Err(_) => break,
        }
    }
    Ok(String::from_utf8_lossy(&body).into_owned())
}
