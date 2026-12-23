//! Helpers the sites of this batch share: JavaScript object literals read as JSON, Next.js page data, regex lookups,
//! crypto and random helpers.

use crate::extract::util::{html_unescape, json_at};
use serde_json::Value;

/// The first capture group of the first pattern in `pats` that matches `text`.
pub fn search(text: &str, pats: &[&str]) -> Option<String> {
    pats.iter().find_map(|p| crate::extract::util::regex_cached(p).ok()?.captures(text).and_then(|c| c.get(1)).map(|m| m.as_str().to_string()))
}

/// Like [`search`], HTML entities decoded and trimmed.
pub fn search_html(text: &str, pats: &[&str]) -> Option<String> {
    search(text, pats).map(|s| html_unescape(s.trim())).filter(|s| !s.is_empty())
}

/// Does `re` match `s`?
pub fn is_match(re: &str, s: &str) -> bool {
    crate::extract::util::regex_cached(re).map(|r| r.is_match(s)).unwrap_or(false)
}

/// The named group `group` (or else the first group) of `re` in `s`.
pub fn cap(re: &str, s: &str, group: &str) -> Option<String> {
    let c = crate::extract::util::regex_cached(re).ok()?.captures(s)?;
    c.name(group).or_else(|| c.get(1)).map(|m| m.as_str().to_string())
}

/// The `__NEXT_DATA__` JSON of a Next.js page.
pub fn next_data(html: &str) -> Option<Value> {
    let m = crate::extract::util::regex_cached(r#"<script[^>]+id=["']__NEXT_DATA__["'][^>]*>"#).ok()?.find(html)?;
    json_at(html, m.end())
}

/// The JavaScript object or array literal that starts right after the first match of `marker` (a regex), read as JSON:
/// first as is, then through [`js_to_json`] (unquoted keys, single quotes, `undefined`, trailing commas).
pub fn js_after(text: &str, marker: &str) -> Option<Value> {
    let m = crate::extract::util::regex_cached(marker).ok()?.find(text)?;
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
