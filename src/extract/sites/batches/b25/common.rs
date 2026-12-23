//! Helpers shared by the batch-25 sites: cached regexes, HTML attributes and elements, JS object literals.

use crate::extract::util::{html_unescape, json_after_re};
use crate::extract::Media;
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

/// The whole first element (start tag included) whose class list has `class`.
pub fn element_html_by_class(html: &str, class: &str) -> Option<String> {
    let re = rx(&format!(
        r#"(?is)<([a-zA-Z][\w-]*)\b[^>]*\sclass\s*=\s*["'](?:[^"']*\s)?{}(?:\s[^"']*)?["'][^>]*>"#,
        regex::escape(class)
    ));
    let c = re.captures(html)?;
    let m = c.get(0)?;
    let inner = inner_from(html, &c[1], m.end())?;
    Some(format!("{}{}</{}>", m.as_str(), inner, &c[1]))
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
        assert_eq!(element_html_by_class(h, "text").as_deref(), Some(r#"<p class="text">t</p>"#));
        let a = attrs(r#"<div id="p" data-x='{"a":1}' data-y="a &amp; b">"#);
        assert_eq!(a["data-x"], r#"{"a":1}"#);
        assert_eq!(a["data-y"], "a & b");
        assert_eq!(start_tag_by_id(r#"<b><div class="k" id="player_div_id" data-a="1"></div>"#, "player_div_id").as_deref(), Some(r#"<div class="k" id="player_div_id" data-a="1">"#));
        assert_eq!(js_object_after("App.Player.Init({File: 'a.m3u8', N: 2,});", r"App\.Player\.Init\("), Some(json!({"File": "a.m3u8", "N": 2})));
        assert_eq!(str_to_int("1,050,343"), Some(1050343));
    }
}
