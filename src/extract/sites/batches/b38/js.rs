//! JavaScript object literals as JSON (a copy of batch 13's helper, by way of batch 21), and Nuxt 2 payloads.

/// A JavaScript object literal as JSON, the common cases yt-dlp's `js_to_json` covers: single-quoted and template
/// strings, unquoted keys, `undefined`/`void 0`/`NaN` as null, `!0`/`!1`, hex numbers and trailing commas.
pub fn js_to_json(js: &str) -> String {
    js_to_json_vars(js, &std::collections::HashMap::new())
}

/// Like [`js_to_json`], with each variable of `vars` replaced by its JSON value (Nuxt's
/// `(function(a,b){return {...}}(1,"x"))` payloads).
pub fn js_to_json_vars(js: &str, vars: &std::collections::HashMap<String, String>) -> String {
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
                    w => out.push_str(vars.get(w).map(String::as_str).unwrap_or("null")),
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

/// The index just past the bracket that closes the one at `start` (`{`, `[` or `(`), strings skipped.
fn close_of(c: &[char], start: usize) -> Option<usize> {
    let mut depth = 0i32;
    let mut i = start;
    while i < c.len() {
        match c[i] {
            q @ ('"' | '\'' | '`') => {
                i += 1;
                while i < c.len() && c[i] != q {
                    if c[i] == '\\' {
                        i += 1;
                    }
                    i += 1;
                }
            }
            '{' | '[' | '(' => depth += 1,
            '}' | ']' | ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i + 1);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// Nuxt 2's payload `window.<name>=(function(a,b,...){return {...}}(1,"x",...))` as JSON, its variables filled in.
pub fn nuxt_payload(page: &str, name: &str) -> Option<serde_json::Value> {
    let re = regex::Regex::new(r"Object\.create\(null(?:,(\{.+?\}))?\)").ok()?;
    let fixed = re.replace_all(page, |c: &regex::Captures| c.get(1).map(|m| m.as_str().to_string()).unwrap_or_else(|| "null".into()));
    // `window.<name>=(function(` or `<name>("<path>", (function(` (the JSONP form); else a plain object literal.
    let start = fixed.find(name)?;
    let marker = "(function(";
    let rel = match fixed[start..].find(marker) {
        Some(r) if !fixed[start..start + r].contains(';') => r,
        _ => return plain_object(&fixed[start..]),
    };
    let at = start + rel + marker.len();
    let c: Vec<char> = fixed[at..].chars().collect();
    let pend = c.iter().position(|ch| *ch == ')')?;
    let params: Vec<String> = c[..pend].iter().collect::<String>().split(',').map(|p| p.trim().to_string()).filter(|p| !p.is_empty()).collect();
    let rest: String = c[pend..].iter().collect();
    let ret = rest.find("return")? + "return".len();
    let rc: Vec<char> = rest[ret..].chars().collect();
    let bstart = rc.iter().position(|ch| *ch == '{' || *ch == '[')?;
    let bend = close_of(&rc, bstart)?;
    let body: String = rc[bstart..bend].iter().collect();
    // After the body: `}(args))`.
    let after: Vec<char> = rc[bend..].iter().copied().skip_while(|ch| ch.is_whitespace() || *ch == '}').collect();
    let mut vars = std::collections::HashMap::new();
    if after.first() == Some(&'(') {
        let aend = close_of(&after, 0)?;
        let args: String = after[1..aend - 1].iter().collect();
        let arr: serde_json::Value = serde_json::from_str(&js_to_json(&format!("[{args}]"))).ok()?;
        for (p, v) in params.iter().zip(arr.as_array()?.iter()) {
            vars.insert(p.clone(), v.to_string());
        }
    }
    serde_json::from_str(&js_to_json_vars(&body, &vars)).ok()
}

/// `<name>={...}` (a Nuxt payload that is a plain object literal).
fn plain_object(from: &str) -> Option<serde_json::Value> {
    let c: Vec<char> = from.chars().collect();
    let b = c.iter().position(|ch| *ch == '{')?;
    let e = close_of(&c, b)?;
    let body: String = c[b..e].iter().collect();
    serde_json::from_str(&js_to_json(&body)).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nuxt() {
        let page = r#"<script>window.__REPLAY__=(function(a,b,c){return {data:[{playback:{type:a,service:{hls_url:"https://x/m.m3u8"}},mediaItem:{title:b,meta:Object.create(null),n:c}}]}}("playable_audio_lr","T 'q'",5));</script>"#;
        let v = nuxt_payload(page, "__REPLAY__").unwrap();
        assert_eq!(v["data"][0]["playback"]["type"], "playable_audio_lr");
        assert_eq!(v["data"][0]["playback"]["service"]["hls_url"], "https://x/m.m3u8");
        assert_eq!(v["data"][0]["mediaItem"]["title"], "T 'q'");
        assert_eq!(v["data"][0]["mediaItem"]["n"], 5);
        assert_eq!(js_to_json("{a:'x',b:!0,}"), r#"{"a":"x","b":true}"#);
        let jsonp = r#"__NUXT_JSONP__("/video/1337", (function(a,b,c,d){return {data:[{stream:{streamId:a,date:b,subcategory:{name:c,onlyCategory:d},number:13,bunnyId:"2f0c",useBunny:d}}],fetch:{},mutations:void 0}}(1337,"2017-04-13 13:53","Misc",true)));"#;
        let v = nuxt_payload(jsonp, "__NUXT_JSONP__").unwrap();
        assert_eq!(v["data"][0]["stream"]["bunnyId"], "2f0c");
        assert_eq!(v["data"][0]["stream"]["streamId"], 1337);
        assert_eq!(v["data"][0]["stream"]["subcategory"]["name"], "Misc");
        let plain = r#"<script>window.__NUXT__={fetch:{"0":{item:{video:"557",title:'T'}}}};</script>"#;
        assert_eq!(nuxt_payload(plain, "__NUXT__").unwrap()["fetch"]["0"]["item"]["video"], "557");
    }
}
