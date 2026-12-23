//! Helpers the batch-31 sites share: regex searches, HTML cleanup, a named cookie, Next.js flight data, Nuxt 2
//! `window.__NUXT__=(function(a,b){...}(x,y))` payloads, Brightcove Playback API answers and Wowza stream links.

use crate::extract::util::{html_unescape, jnum, jstr, unix_from_iso};
use crate::extract::{Format, Http, Media, Subtitle, Thumbnail};
use regex::Regex;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};

/// The first capture group of the first pattern in `pats` that matches `text`.
pub fn search(text: &str, pats: &[&str]) -> Option<String> {
    pats.iter().find_map(|p| Regex::new(p).ok()?.captures(text).and_then(|c| c.get(1)).map(|m| m.as_str().to_string()))
}

/// Every first capture group of `pat` in `text`, in order, without repeats.
pub fn find_all(text: &str, pat: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if let Ok(re) = Regex::new(pat) {
        for c in re.captures_iter(text) {
            if let Some(m) = c.get(1) {
                let s = m.as_str().to_string();
                if !out.contains(&s) {
                    out.push(s);
                }
            }
        }
    }
    out
}

/// `s` without HTML tags (`<br>` and paragraph ends as line breaks), entities decoded, whitespace runs collapsed, as
/// yt-dlp's `clean_html`. `None` when nothing is left.
pub fn clean_html(s: &str) -> Option<String> {
    let br = Regex::new(r"(?i)<br\s*/?>|</p>\s*<p[^>]*>").ok()?;
    let tags = Regex::new(r"(?s)<[^>]*>").ok()?;
    let t = br.replace_all(s, "\n");
    let t = tags.replace_all(&t, "");
    let t = html_unescape(&latin_entities(&t));
    let lines: Vec<String> = t.lines().map(|l| l.split_whitespace().collect::<Vec<_>>().join(" ")).collect();
    let out = lines.join("\n").trim().to_string();
    (!out.is_empty()).then_some(out)
}

/// The named accented-letter and punctuation entities (`&eacute;`, `&rsquo;`) that `html_unescape` leaves alone.
pub fn latin_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let Ok(re) = Regex::new(r"&([a-zA-Z]+);") else { return s.to_string() };
    re.replace_all(s, |c: &regex::Captures| {
        let name = &c[1];
        let base = |b: char, mark: &str| -> Option<char> {
            let table: &[(char, &str, char)] = &[
                ('a', "acute", 'á'), ('a', "grave", 'à'), ('a', "circ", 'â'), ('a', "uml", 'ä'), ('a', "tilde", 'ã'), ('a', "ring", 'å'),
                ('e', "acute", 'é'), ('e', "grave", 'è'), ('e', "circ", 'ê'), ('e', "uml", 'ë'),
                ('i', "acute", 'í'), ('i', "grave", 'ì'), ('i', "circ", 'î'), ('i', "uml", 'ï'),
                ('o', "acute", 'ó'), ('o', "grave", 'ò'), ('o', "circ", 'ô'), ('o', "uml", 'ö'), ('o', "tilde", 'õ'), ('o', "slash", 'ø'),
                ('u', "acute", 'ú'), ('u', "grave", 'ù'), ('u', "circ", 'û'), ('u', "uml", 'ü'),
                ('n', "tilde", 'ñ'), ('c', "cedil", 'ç'), ('y', "acute", 'ý'), ('y', "uml", 'ÿ'),
            ];
            let lower = b.to_ascii_lowercase();
            let ch = table.iter().find(|(l, m, _)| *l == lower && *m == mark).map(|t| t.2)?;
            Some(if b.is_ascii_uppercase() { ch.to_uppercase().next().unwrap_or(ch) } else { ch })
        };
        let mut chars = name.chars();
        let first = chars.next().unwrap_or(' ');
        let out = base(first, chars.as_str()).or(match name {
            "szlig" => Some('ß'),
            "AElig" => Some('Æ'),
            "aelig" => Some('æ'),
            "rsquo" | "lsquo" => Some('’'),
            "rdquo" => Some('”'),
            "ldquo" => Some('“'),
            "laquo" => Some('«'),
            "raquo" => Some('»'),
            "hellip" => Some('…'),
            "ndash" => Some('–'),
            "mdash" => Some('—'),
            "euro" => Some('€'),
            "deg" => Some('°'),
            _ => None,
        });
        out.map(|c| c.to_string()).unwrap_or_else(|| c[0].to_string())
    })
    .into_owned()
}

/// The value of cookie `name` that dx would send to `url` (from `--cookies`), never logged.
pub fn cookie(http: &Http, url: &str, name: &str) -> Option<String> {
    let header = http.cookie_header(url)?;
    header
        .split("; ")
        .filter_map(|p| p.split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.to_string())
        .filter(|v| !v.is_empty())
}

/// The value of the first cookie for `url` whose name starts with `prefix` and ends with `suffix`.
pub fn cookie_like(http: &Http, url: &str, prefix: &str, suffix: &str) -> Option<String> {
    let header = http.cookie_header(url)?;
    header
        .split("; ")
        .filter_map(|p| p.split_once('='))
        .find(|(k, _)| k.starts_with(prefix) && k.ends_with(suffix))
        .map(|(_, v)| v.to_string())
        .filter(|v| !v.is_empty())
}

/// The page's React Server Components payload (`self.__next_f.push([1, "..."])` pieces), decoded and joined.
pub fn next_flight(html: &str) -> String {
    let Ok(re) = Regex::new(r#"self\.__next_f\.push\(\[1,\s*("(?:[^"\\]|\\.)*")\]\)"#) else { return String::new() };
    re.captures_iter(html).filter_map(|c| serde_json::from_str::<String>(&c[1]).ok()).collect()
}

/// A JavaScript object literal as JSON, the cases yt-dlp's `js_to_json` covers: single-quoted and template strings,
/// unquoted keys, `undefined`/`void 0` as null, `!0`/`!1`, hex numbers, trailing commas, and identifiers given in
/// `vars` replaced by their JSON values (the arguments of a Nuxt 2 payload function).
pub fn js_to_json(js: &str, vars: &HashMap<String, String>) -> String {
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
            // A key, unless it is the `b` of a `a ? b : c` (not used in payloads).
            if j < c.len() && c[j] == ':' {
                out.push('"');
                out.push_str(&word);
                out.push('"');
            } else if let Some(v) = vars.get(&word) {
                out.push_str(v);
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

/// Splits a JavaScript argument list at its top-level commas.
fn split_args(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut cur = String::new();
    let mut esc = false;
    for ch in s.chars() {
        if let Some(q) = quote {
            cur.push(ch);
            if esc {
                esc = false;
            } else if ch == '\\' {
                esc = true;
            } else if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' | '`' => {
                quote = Some(ch);
                cur.push(ch);
            }
            '{' | '[' | '(' => {
                depth += 1;
                cur.push(ch);
            }
            '}' | ']' | ')' => {
                depth -= 1;
                cur.push(ch);
            }
            ',' if depth == 0 => out.push(std::mem::take(&mut cur)),
            _ => cur.push(ch),
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur);
    }
    out
}

/// The `window.__NUXT__` payload of a Nuxt 2 page, plain object or `(function(a,b,...){return {...}}(x,y,...))`.
pub fn nuxt2_data(html: &str) -> Option<Value> {
    let start = html.find("window.__NUXT__")?;
    let rest = &html[start..];
    let end = rest.find("</script>").unwrap_or(rest.len());
    let body = rest[..end].trim_end().trim_end_matches(';');
    let body = body.splitn(2, '=').nth(1)?.trim();
    if body.starts_with('{') {
        return serde_json::from_str(&js_to_json(body, &HashMap::new())).ok();
    }
    let re = Regex::new(r"(?s)^\(function\(([^)]*)\)\s*\{\s*return\s*(.*)\}\s*\((.*)\)\s*\)$").ok()?;
    let c = re.captures(body)?;
    let names: Vec<String> = c[1].split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    let args = split_args(&c[3]);
    let mut vars = HashMap::new();
    for (i, n) in names.iter().enumerate() {
        let v = args.get(i).map(|a| js_to_json(a.trim(), &HashMap::new())).unwrap_or_else(|| "null".into());
        vars.insert(n.clone(), v);
    }
    let obj = c[2].trim().trim_end_matches(';').trim();
    serde_json::from_str(&js_to_json(obj, &vars)).ok()
}

/// A Brightcove Playback API answer (`sources`, `name`, `duration` in ms, `text_tracks`) as a Media. `drm` is set when
/// sources were left out because they need a DRM key system.
pub fn brightcove_playback(v: &Value, id: &str, drm: &mut bool) -> Media {
    let mut formats: Vec<Format> = Vec::new();
    let sources: Vec<&Value> = v["sources"].as_array().map(|a| a.iter().collect()).unwrap_or_default();
    let any_https = sources.iter().any(|s| jstr(s, &["src"]).is_some_and(|u| u.starts_with("https:")));
    for s in sources {
        let Some(src) = jstr(s, &["src"]) else { continue };
        if any_https && src.starts_with("http:") {
            continue;
        }
        if s.get("key_systems").is_some_and(|k| k.as_object().is_some_and(|o| !o.is_empty())) {
            *drm = true;
            continue;
        }
        let t = jstr(s, &["type"]).unwrap_or_default().to_ascii_lowercase();
        let container = jstr(s, &["container"]).unwrap_or_default();
        if formats.iter().any(|f| f.url == src) {
            continue;
        }
        if t.contains("mpegurl") || container == "M2TS" {
            formats.push(Format::hls(&format!("hls-{}", formats.len()), &src));
        } else if t.contains("dash") {
            formats.push(Format::dash(&format!("dash-{}", formats.len()), &src));
        } else if !t.contains("ism") && (container == "MP4" || t.contains("mp4") || src.contains(".mp4")) {
            let h = jnum(s, &["height"]).map(|x| x as u32);
            let mut f = Format::http(&format!("http-{}", h.map(|h| format!("{h}p")).unwrap_or_else(|| formats.len().to_string())), &src, "mp4");
            f.height = h;
            f.width = jnum(s, &["width"]).map(|x| x as u32);
            f.tbr = jnum(s, &["avg_bitrate"]).map(|b| b / 1000.0);
            formats.push(f);
        }
    }
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for t in v["text_tracks"].as_array().into_iter().flatten() {
        if jstr(t, &["kind"]).is_some_and(|k| k != "captions" && k != "subtitles") {
            continue;
        }
        let Some(src) = jstr(t, &["src"]).filter(|s| s.starts_with("http")) else { continue };
        let lang = jstr(t, &["srclang"]).unwrap_or_else(|| "en".into()).to_lowercase();
        subtitles.entry(lang).or_default().push(Subtitle { url: src, ext: "vtt".into(), name: jstr(t, &["label"]) });
    }
    let duration = jnum(v, &["duration"]).map(|d| d / 1000.0).filter(|d| *d > 0.0);
    let thumb = jstr(v, &["poster"]).or_else(|| jstr(v, &["thumbnail"]));
    let ts = jstr(v, &["published_at"]).and_then(|t| unix_from_iso(&t));
    Media {
        id: jstr(v, &["id"]).unwrap_or_else(|| id.to_string()),
        title: jstr(v, &["name"]).unwrap_or_else(|| id.to_string()),
        description: jstr(v, &["description"]).or_else(|| jstr(v, &["long_description"])),
        duration,
        timestamp: ts,
        upload_date: ts.map(crate::extract::util::date_from_unix),
        thumbnail: thumb.clone(),
        thumbnails: thumb.map(|url| vec![Thumbnail { url, width: None, height: None }]).unwrap_or_default(),
        tags: v["tags"].as_array().map(|a| a.iter().filter_map(|t| t.as_str().map(str::to_string)).collect()).unwrap_or_default(),
        formats,
        subtitles,
        ..Default::default()
    }
}

/// The HTTP links of a Wowza RTMP stream (`rtmp://host/app/mp4:file.mp4`): its HLS playlist and DASH manifest, as
/// yt-dlp's `_extract_wowza_formats` derives them.
pub fn wowza_formats(rtmp_url: &str) -> Vec<Format> {
    let Some(rest) = rtmp_url.split_once("://").map(|(_, r)| r) else { return Vec::new() };
    let base = format!("https://{}", rest.trim_end_matches('/'));
    let base = base
        .trim_end_matches("/playlist.m3u8")
        .trim_end_matches("/manifest.mpd")
        .trim_end_matches("/manifest.f4m")
        .to_string();
    vec![Format::hls("hls", &format!("{base}/playlist.m3u8")), Format::dash("dash", &format!("{base}/manifest.mpd"))]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nuxt2_function_payload() {
        let html = r#"<script>window.__NUXT__=(function(a,b,c,d,e,f){return {layout:"default",data:[{data:{id:"FB",title:"Q-dance x",durationInSeconds:f,subscription:{level:f,title:"Free"},type:"VOD",description:c,vodAvailable:d,event:a,url:"https://x.y/z"},videoId:"146542138"}],state:{list:[1,2,]}}}(null,false,"",true,0,10));</script>"#;
        let v = nuxt2_data(html).unwrap();
        let d = &v["data"][0]["data"];
        assert_eq!(d["title"], "Q-dance x");
        assert_eq!(d["durationInSeconds"], 10);
        assert_eq!(d["subscription"]["level"], 10);
        assert_eq!(d["vodAvailable"], true);
        assert!(d["event"].is_null());
        assert_eq!(d["url"], "https://x.y/z");
        assert_eq!(v["data"][0]["videoId"], "146542138");
        assert_eq!(v["state"]["list"][1], 2);
    }

    #[test]
    fn nuxt2_plain_object() {
        let html = r#"<script>window.__NUXT__={data:[{data:{title:'A b'}}]};</script>"#;
        assert_eq!(nuxt2_data(html).unwrap()["data"][0]["data"]["title"], "A b");
    }

    #[test]
    fn clean() {
        assert_eq!(clean_html("<p>Hello &amp; <b>bye</b></p><p>x</p>").as_deref(), Some("Hello & bye\nx"));
        assert_eq!(clean_html("<p> </p>"), None);
        assert_eq!(clean_html("pyr&eacute;n&Eacute;es &rsquo; &amp;x &bogus;").as_deref(), Some("pyrénÉes ’ &x &bogus;"));
    }

    #[test]
    fn wowza() {
        let f = wowza_formats("rtmp://dist.bx1.be/vod/mp4:abc.mp4");
        assert_eq!(f[0].url, "https://dist.bx1.be/vod/mp4:abc.mp4/playlist.m3u8");
        assert_eq!(f[1].url, "https://dist.bx1.be/vod/mp4:abc.mp4/manifest.mpd");
    }

    #[test]
    fn flight() {
        let html = r#"<script>self.__next_f.push([1,"a:{\"x\":1}"])</script><script>self.__next_f.push([1,"\n"])</script>"#;
        assert_eq!(next_flight(html), "a:{\"x\":1}\n");
    }

    #[test]
    fn brightcove() {
        let v: Value = serde_json::from_str(
            r#"{"id":"1","name":"Ep","duration":61000,"sources":[{"src":"https://a/m.m3u8","type":"application/x-mpegURL"},{"src":"https://a/d.mpd","type":"application/dash+xml","key_systems":{"com.widevine.alpha":{}}},{"src":"https://a/v.mp4","container":"MP4","height":720}]}"#,
        )
        .unwrap();
        let mut drm = false;
        let m = brightcove_playback(&v, "x", &mut drm);
        assert!(drm);
        assert_eq!(m.title, "Ep");
        assert_eq!(m.duration, Some(61.0));
        assert_eq!(m.formats.len(), 2);
        assert_eq!(m.formats[1].height, Some(720));
    }
}
