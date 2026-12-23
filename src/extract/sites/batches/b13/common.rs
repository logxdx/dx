//! Helpers the sites of this batch share: JavaScript object literals read as JSON, regex lookups, the `#dx-item=`
//! link convention, and the small crypto, encoding and random helpers the web players use.

use crate::extract::util::{html_unescape, json_at};
use serde_json::Value;

/// The first capture group of the first pattern in `pats` that matches `text`.
pub fn search(text: &str, pats: &[&str]) -> Option<String> {
    pats.iter().find_map(|p| crate::extract::util::regex_cached(p).ok()?.captures(text).and_then(|c| c.get(1)).map(|m| m.as_str().to_string()))
}

/// The named group `group` (or else the first group) of `re` in `s`.
pub fn cap(re: &str, s: &str, group: &str) -> Option<String> {
    let c = crate::extract::util::regex_cached(re).ok()?.captures(s)?;
    c.name(group).or_else(|| c.get(1)).map(|m| m.as_str().to_string())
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


/// Seconds since 1970, now.
pub fn now_secs() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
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

/// The value of cookie `name` that `--cookies` holds for `url` (never logged).
pub fn cookie(http: &crate::extract::Http, url: &str, name: &str) -> Option<String> {
    http.cookie_header(url)?
        .split("; ")
        .find_map(|kv| kv.split_once('=').filter(|(k, _)| *k == name).map(|(_, v)| v.to_string()))
}

/// A playlist item that can't be opened by its own link: `<page>#dx-item=<id>`, read back by [`split_item`].
pub fn item_link(page: &str, id: &str) -> String {
    format!("{}#dx-item={}", page.split('#').next().unwrap_or(page), crate::extract::util::enc(id))
}

/// The page and the item id of a link made by [`item_link`].
pub fn split_item(url: &str) -> (String, Option<String>) {
    match url.split_once("#dx-item=") {
        Some((page, id)) => {
            let id = url::form_urlencoded::parse(format!("x={id}").as_bytes()).next().map(|(_, v)| v.into_owned());
            (page.to_string(), id)
        }
        None => (url.to_string(), None),
    }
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

/// A random version-4 UUID, as the web players make up for a device id.
pub fn uuid4() -> String {
    let mut x = [0u8; 16];
    x[..8].copy_from_slice(&rand_u64().to_be_bytes());
    x[8..].copy_from_slice(&rand_u64().to_be_bytes());
    x[6] = (x[6] & 0x0f) | 0x40;
    x[8] = (x[8] & 0x3f) | 0x80;
    let h: String = x.iter().map(|b| format!("{b:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
}

/// HMAC-SHA256 of `msg` under `key`, as lowercase hex.
pub fn hmac_sha256_hex(key: &[u8], msg: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut k = [0u8; 64];
    if key.len() > 64 {
        k[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let ipad: Vec<u8> = k.iter().map(|b| b ^ 0x36).collect();
    let opad: Vec<u8> = k.iter().map(|b| b ^ 0x5c).collect();
    let inner = Sha256::new().chain_update(&ipad).chain_update(msg).finalize();
    let outer = Sha256::new().chain_update(&opad).chain_update(inner).finalize();
    outer.iter().map(|b| format!("{b:02x}")).collect()
}

/// RC4 of `data` under `key`, each output byte as one char (Latin-1, as yt-dlp's `rc4` returns it).
pub fn rc4(data: &[u8], key: &[u8]) -> String {
    let mut s: Vec<u8> = (0..=255).collect();
    let mut j = 0usize;
    for i in 0..256 {
        j = (j + s[i] as usize + key[i % key.len()] as usize) % 256;
        s.swap(i, j);
    }
    let (mut i, mut j) = (0usize, 0usize);
    let mut out = String::with_capacity(data.len());
    for &b in data {
        i = (i + 1) % 256;
        j = (j + s[i] as usize) % 256;
        s.swap(i, j);
        out.push((b ^ s[(s[i] as usize + s[j] as usize) % 256]) as char);
    }
    out
}

/// The text of an HTML fragment: tags dropped (`<br>` as a new line), entities decoded, trimmed.
pub fn clean_html(s: &str) -> String {
    let s = crate::extract::util::regex_cached(r"(?i)<br\s*/?>").map(|r| r.replace_all(s, "\n").into_owned()).unwrap_or_else(|_| s.to_string());
    let s = crate::extract::util::regex_cached(r"(?s)<[^>]*>").map(|r| r.replace_all(&s, "").into_owned()).unwrap_or(s);
    html_unescape(s.trim())
}

/// The inner HTML of the first element whose `id` is `id` (up to the first closing tag of its kind).
pub fn element_by_id(html: &str, id: &str) -> Option<String> {
    let re = crate::extract::util::regex_cached(&format!(r#"(?s)<([a-zA-Z][\w-]*)\b[^>]*\sid\s*=\s*["']{}["'][^>]*>"#, regex::escape(id))).ok()?;
    let c = re.captures(html)?;
    let tag = c.get(1)?.as_str().to_ascii_lowercase();
    let start = c.get(0)?.end();
    let end = html[start..].to_ascii_lowercase().find(&format!("</{tag}>"))?;
    Some(html[start..start + end].to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodings_and_crypto() {
        assert_eq!(base64_encode(b"any carnal pleas", false), "YW55IGNhcm5hbCBwbGVhcw==");
        assert_eq!(base64_encode(b"\xfb\xff", true), "-_8=");
        assert_eq!(base64_encode(b"abc", false), "YWJj");
        // RFC 4231, test case 2.
        assert_eq!(
            hmac_sha256_hex(b"Jefe", b"what do ya want for nothing?"),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        // RC4 test vector ("Key", "Plaintext").
        let out: Vec<u8> = rc4(b"Plaintext", b"Key").chars().map(|c| c as u8).collect();
        assert_eq!(out, vec![0xbb, 0xf3, 0x16, 0xe8, 0xd9, 0x40, 0xaf, 0x0a, 0xd3]);
        let u = uuid4();
        assert_eq!(u.len(), 36);
        assert_eq!(&u[14..15], "4");
    }

    #[test]
    fn items_and_html() {
        let l = item_link("https://x.com/p?a=1#frag", "a b");
        assert_eq!(l, "https://x.com/p?a=1#dx-item=a+b");
        assert_eq!(split_item(&l), ("https://x.com/p?a=1".to_string(), Some("a b".to_string())));
        assert_eq!(clean_html(" <p>a<br/>b &amp; c</p> "), "a\nb & c");
        assert_eq!(element_by_id(r#"<div class="x" id="t"><b>hi</b></div>"#, "t").as_deref(), Some("<b>hi</b>"));
    }
}
