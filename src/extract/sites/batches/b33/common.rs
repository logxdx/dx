//! Helpers the sites of this batch share (copied from batch 27, which copied them from 08): regex lookups, JavaScript
//! object literals read as JSON, Next.js page data, cookies; plus Nuxt 3 payloads (from batch 22), Next.js flight
//! data, and a token-authorised Brightcove Playback API call (the part of Brightcove that Paramount Press Express needs).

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

/// The page's React Server Components payload (`self.__next_f.push([1, "..."])` pieces), decoded and joined.
pub fn next_flight(html: &str) -> String {
    let Ok(re) = crate::extract::util::regex_cached(r#"self\.__next_f\.push\(\[1,\s*("(?:[^"\\]|\\.)*")\]\)"#) else { return String::new() };
    re.captures_iter(html).filter_map(|c| serde_json::from_str::<String>(&c[1]).ok()).collect()
}

/// The Nuxt 3 page payload (`<script id="__NUXT_DATA__">`, devalue's flat array) rebuilt into plain JSON, or a
/// Nuxt 2 `window.__NUXT__ = {...}` object (yt-dlp's `_search_nuxt_json`; copied from batch 22).
pub fn nuxt_data(html: &str) -> Option<Value> {
    if let Some(raw) = search(html, &[r#"(?s)<script[^>]+id=["']__NUXT_DATA__["'][^>]*>(.*?)</script>"#]) {
        let arr: Vec<Value> = serde_json::from_str(&raw).ok()?;
        return Some(devalue(&arr, 0, 0));
    }
    js_after(html, r"window\.__NUXT__\s*=")
}

/// Value `idx` of a devalue flat array, its references followed.
fn devalue(arr: &[Value], idx: i64, depth: usize) -> Value {
    if idx < 0 || depth > 96 {
        return Value::Null;
    }
    let Some(v) = arr.get(idx as usize) else { return Value::Null };
    let r = |x: &Value| x.as_i64().map(|i| devalue(arr, i, depth + 1)).unwrap_or(Value::Null);
    match v {
        Value::Array(a) => match a.first().and_then(|t| t.as_str()) {
            Some("Reactive" | "ShallowReactive" | "Ref" | "ShallowRef" | "NuxtError" | "Island" | "Object") => a.get(1).map(r).unwrap_or(Value::Null),
            Some("EmptyRef" | "EmptyShallowRef" | "null" | "undefined") => Value::Null,
            Some("Date" | "BigInt" | "URL" | "RegExp") => a.get(1).cloned().unwrap_or(Value::Null),
            Some("Set") => Value::Array(a[1..].iter().map(r).collect()),
            Some("Map") => Value::Object(
                a[1..]
                    .chunks(2)
                    .filter_map(|kv| {
                        let k = r(&kv[0]);
                        let k = k.as_str().map(str::to_string).unwrap_or_else(|| k.to_string());
                        Some((k, r(kv.get(1)?)))
                    })
                    .collect(),
            ),
            _ => Value::Array(a.iter().map(r).collect()),
        },
        Value::Object(o) => Value::Object(o.iter().map(|(k, x)| (k.clone(), r(x))).collect()),
        other => other.clone(),
    }
}

/// A random version-4 UUID.
pub fn uuid4() -> String {
    let (a, b) = (rand_u64(), rand_u64());
    let h = format!("{a:016x}{b:016x}");
    format!("{}-{}-4{}-{:x}{}-{}", &h[0..8], &h[8..12], &h[13..16], 8 + (b >> 62), &h[17..20], &h[20..32])
}

/// The `name="value"` hidden `<input>`s of a page (yt-dlp's `_hidden_inputs`).
pub fn hidden_inputs(html: &str) -> std::collections::HashMap<String, String> {
    let mut out = std::collections::HashMap::new();
    let Ok(re) = crate::extract::util::regex_cached(r"(?i)<input\b[^>]*>") else { return out };
    for m in re.find_iter(html) {
        let tag = m.as_str();
        let attr = |n: &str| cap(&format!(r#"(?i)\b{n}\s*=\s*["']([^"']*)["']"#), tag, "");
        if attr("type").map(|t| t.eq_ignore_ascii_case("hidden")) != Some(true) {
            continue;
        }
        if let (Some(k), Some(v)) = (attr("name").or_else(|| attr("id")), attr("value")) {
            out.insert(k, html_unescape(&v));
        }
    }
    out
}

/// A Brightcove video through the Playback API with the player's policy key and a page-issued bearer token
/// (`edge-auth.api.brightcove.com`, which dx's own Brightcove extractor doesn't call). DRM sources are left out.
pub async fn brightcove_token(
    http: &crate::extract::Http,
    account: &str,
    player: &str,
    embed: &str,
    video_id: &str,
    token: &str,
    referer: &str,
) -> crate::extract::Result<crate::extract::Media> {
    use crate::extract::util::{date_from_unix, jnum, jstr, unix_from_iso};
    use crate::extract::{ExtractError, Format, Media, Subtitle};
    let base = format!("https://players.brightcove.net/{account}/{player}_{embed}");
    let pk = match http.get_json(&format!("{base}/config.json"), &[("Referer", referer)]).await {
        Ok(c) => jstr(&c, &["video_cloud", "policy_key"]),
        Err(_) => None,
    };
    let pk = match pk {
        Some(k) => k,
        None => {
            let (_, js) = http.get_text(&format!("{base}/index.min.js"), &[("Referer", referer)]).await?;
            search(&js, &[r#"policyKey\s*:\s*["']([^"']+)"#]).ok_or_else(|| ExtractError::parse("Brightcove: no policy key"))?
        }
    };
    let api = format!("https://edge-auth.api.brightcove.com/playback/v1/accounts/{account}/videos/{video_id}");
    let accept = format!("application/json;pk={pk}");
    let bearer = format!("Bearer {token}");
    let origin = crate::extract::util::origin(referer).unwrap_or_default();
    let (status, v) = http
        .get_json_status(&api, &[("Accept", &accept), ("Authorization", &bearer), ("Referer", referer), ("Origin", &origin)])
        .await?;
    if status >= 400 {
        let err = v.as_array().and_then(|a| a.first()).cloned().unwrap_or(v);
        let msg = jstr(&err, &["message"]).or_else(|| jstr(&err, &["error_code"])).unwrap_or_else(|| format!("HTTP {status}"));
        if jstr(&err, &["error_subcode"]).as_deref() == Some("CLIENT_GEO") {
            return Err(ExtractError::new("GEO_BLOCKED", format!("Brightcove: {msg}")));
        }
        return Err(ExtractError::unavailable(format!("Brightcove: {msg}")));
    }
    let mut formats: Vec<Format> = Vec::new();
    let mut drm = false;
    for s in v["sources"].as_array().into_iter().flatten() {
        if s["key_systems"].as_object().is_some_and(|k| !k.is_empty()) {
            drm = true;
            continue;
        }
        let Some(src) = jstr(s, &["src"]).filter(|u| u.starts_with("https://") || u.starts_with("http://")) else { continue };
        if formats.iter().any(|f| f.url == src) {
            continue;
        }
        let ty = jstr(s, &["type"]).unwrap_or_default().to_ascii_lowercase();
        let mut f = if ty.contains("mpegurl") {
            Format::hls("hls", &src)
        } else if ty.contains("dash") {
            Format::dash("dash", &src)
        } else {
            let h = jnum(s, &["height"]).map(|x| x as u32);
            let mut f = Format::http(&format!("mp4-{}", h.unwrap_or(0)), &src, "mp4");
            f.height = h;
            f.width = jnum(s, &["width"]).map(|x| x as u32);
            f.tbr = jnum(s, &["avg_bitrate"]).map(|b| b / 1000.0);
            f.filesize = jnum(s, &["size"]).map(|x| x as u64);
            f
        };
        f.http_headers.insert("Referer".into(), referer.to_string());
        formats.push(f);
    }
    if formats.is_empty() && drm {
        return Err(ExtractError::drm("Brightcove"));
    }
    let mut subtitles = std::collections::BTreeMap::new();
    for t in v["text_tracks"].as_array().into_iter().flatten().filter(|t| t["kind"] == "captions" || t["kind"] == "subtitles") {
        if let Some(src) = jstr(t, &["src"]) {
            subtitles.entry(jstr(t, &["srclang"]).unwrap_or_else(|| "en".into())).or_insert_with(Vec::new).push(Subtitle { url: src, ext: "vtt".into(), name: jstr(t, &["label"]) });
        }
    }
    let ts = jstr(&v, &["published_at"]).and_then(|t| unix_from_iso(&t));
    Ok(Media {
        id: jstr(&v, &["id"]).unwrap_or_else(|| video_id.to_string()),
        title: jstr(&v, &["name"]).unwrap_or_else(|| video_id.to_string()),
        extractor: "BrightcoveNew".into(),
        webpage_url: format!("{base}/index.html?videoId={video_id}"),
        description: jstr(&v, &["description"]).or_else(|| jstr(&v, &["long_description"])),
        uploader_id: jstr(&v, &["account_id"]),
        duration: jnum(&v, &["duration"]).map(|d| d / 1000.0).filter(|d| *d > 0.0),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnail: jstr(&v, &["poster"]),
        tags: v["tags"].as_array().map(|a| a.iter().filter_map(|t| t.as_str().map(str::to_string)).collect()).unwrap_or_default(),
        formats,
        subtitles,
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nuxt3_payload() {
        let html = r#"<script type="application/json" id="__NUXT_DATA__" data-ssr="true">[["Reactive",1],{"data":2},{"videoData":3},{"title":4,"tags":5},"Hello",["Set",4]]</script>"#;
        let v = nuxt_data(html).unwrap();
        assert_eq!(v.pointer("/data/videoData/title").and_then(|t| t.as_str()), Some("Hello"));
        assert_eq!(v.pointer("/data/videoData/tags/0").and_then(|t| t.as_str()), Some("Hello"));
    }

    #[test]
    fn helpers() {
        let u = uuid4();
        assert_eq!(u.len(), 36);
        assert_eq!(&u[14..15], "4");
        let h = hidden_inputs(r#"<input type="hidden" name="userid" value="168"><input type="text" name="x" value="1"><input value="20" type='hidden' id="duration">"#);
        assert_eq!(h.get("userid").map(String::as_str), Some("168"));
        assert_eq!(h.get("duration").map(String::as_str), Some("20"));
        assert!(!h.contains_key("x"));
        let html = r#"<script>self.__next_f.push([1,"a:{\"x\":1}\n"])</script><script>self.__next_f.push([1,"b"])</script>"#;
        assert_eq!(next_flight(html), "a:{\"x\":1}\nb");
        assert_eq!(js_to_json("{a: 'b', c: [1,2,],}"), r#"{"a": "b", "c": [1,2]}"#);
    }
}
