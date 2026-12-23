//! Helpers the batch-30 sites share: regex searches, HTML5 `<video>` sources, KVS player files (copied from b06,
//! whose helpers are private to that slot), Next.js page data.

use crate::extract::util::{html_unescape, url_ext, url_join};
use crate::extract::Format;
use regex::Regex;
use serde_json::Value;
use std::collections::HashMap;

/// The first capture group of the first pattern in `pats` that matches `text`.
pub fn search(text: &str, pats: &[&str]) -> Option<String> {
    pats.iter().find_map(|p| Regex::new(p).ok()?.captures(text).and_then(|c| c.get(1)).map(|m| m.as_str().to_string()))
}

/// Like [`search`], tags stripped, HTML entities decoded and trimmed; empty answers are `None`.
pub fn search_html(text: &str, pats: &[&str]) -> Option<String> {
    search(text, pats).map(|s| html_unescape(strip_tags(&s).trim())).filter(|s| !s.is_empty())
}

/// Every first capture group of `pat` in `text`.
pub fn find_all(text: &str, pat: &str) -> Vec<String> {
    Regex::new(pat)
        .map(|re| re.captures_iter(text).filter_map(|c| c.get(1)).map(|m| m.as_str().to_string()).collect())
        .unwrap_or_default()
}

/// `s` without HTML tags, whitespace runs collapsed.
pub fn strip_tags(s: &str) -> String {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let t = RE.get_or_init(|| Regex::new(r"(?s)<[^>]*>").expect("valid regex")).replace_all(s, " ");
    t.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A height from a label such as `720p`, `hd_1080`, `mp4_480` or `1080`.
pub fn height_of(label: &str) -> Option<u32> {
    let c = Regex::new(r"(?i)(?:^|[^\d])(\d{3,4})(?:p|$|[^\d])").ok()?.captures(label)?;
    c[1].parse().ok().filter(|h| (100..=4320).contains(h))
}

/// The attribute `name` of an HTML tag.
fn attr(tag: &str, name: &str) -> Option<String> {
    let re = Regex::new(&format!(r#"(?is)\s{name}\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>"']+))"#)).ok()?;
    let c = re.captures(tag)?;
    c.get(1).or(c.get(2)).or(c.get(3)).map(|m| html_unescape(m.as_str()))
}

/// The files of the first HTML5 `<video>` in `html` (its `<source>` tags and its own `src`), as yt-dlp's
/// `_parse_html5_media_entries` reads them, and the video's poster.
pub fn html5_formats(page_url: &str, html: &str) -> (Vec<Format>, Option<String>) {
    let Some(video) = search(html, &[r"(?is)(<video\b.*?</video>)"]) else { return (Vec::new(), None) };
    let open = search(&video, &[r"(?is)(<video\b[^>]*>)"]).unwrap_or_default();
    let poster = attr(&open, "poster").map(|p| url_join(page_url, &p));
    let mut tags: Vec<String> = find_all(&video, r"(?is)(<source\b[^>]*>)");
    if attr(&open, "src").is_some() {
        tags.insert(0, open.clone());
    }
    let mut out: Vec<Format> = Vec::new();
    for tag in tags {
        let Some(src) = attr(&tag, "src").filter(|s| !s.trim().is_empty()) else { continue };
        let u = url_join(page_url, &src);
        if out.iter().any(|f| f.url == u) {
            continue;
        }
        let mime = attr(&tag, "type").unwrap_or_default().to_ascii_lowercase();
        let label = attr(&tag, "title").or_else(|| attr(&tag, "label")).or_else(|| attr(&tag, "res")).or_else(|| attr(&tag, "size"));
        let ext = url_ext(&u).unwrap_or_default();
        if mime.contains("mpegurl") || ext == "m3u8" {
            out.push(Format::hls(&format!("hls-{}", out.len()), &u));
            continue;
        }
        if mime.contains("dash") || ext == "mpd" {
            out.push(Format::dash(&format!("dash-{}", out.len()), &u));
            continue;
        }
        let ext = match ext.as_str() {
            "webm" | "flv" | "mov" => ext,
            _ if mime.contains("webm") => "webm".into(),
            _ => "mp4".into(),
        };
        let id = label.clone().unwrap_or_else(|| format!("http-{}", out.len()));
        let mut f = Format::http(&id, &u, &ext);
        f.height = label.as_deref().and_then(height_of).or_else(|| height_of(&u));
        out.push(f);
    }
    (out, poster)
}

/// A video page of the AlphaPorno / HellPorno network (a "bravoplayer" HTML5 `<video>`, `og:video:*` metadata):
/// its formats, poster, duration, release time and keywords. `None` when the page has no player.
pub fn bravo_page(page_url: &str, html: &str) -> Option<crate::extract::Media> {
    use crate::extract::util::{meta, unix_from_iso, date_from_unix};
    let (mut formats, poster) = html5_formats(page_url, html);
    // Older pages: `video_url: '...'` in the player setup.
    if formats.is_empty() {
        if let Some(u) = search(html, &[r"video_url\s*:\s*'([^']+)'"]) {
            formats.push(Format::http("mp4", &url_join(page_url, &u), "mp4"));
        }
    }
    if formats.is_empty() {
        return None;
    }
    for f in &mut formats {
        f.http_headers.insert("Referer".into(), page_url.to_string());
    }
    let ts = meta(html, &["og:video:release_date", "uploaddate"]).and_then(|d| unix_from_iso(&d));
    let tags: Vec<String> = meta(html, &["keywords"])
        .unwrap_or_default()
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    Some(crate::extract::Media {
        webpage_url: page_url.to_string(),
        thumbnail: poster.or_else(|| meta(html, &["og:image", "thumbnail"])),
        duration: meta(html, &["og:video:duration", "duration"]).and_then(|d| crate::extract::util::parse_duration(&d)),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        tags,
        age_limit: Some(18),
        formats,
        ..Default::default()
    })
}

/// The page's Next.js data (`<script id="__NEXT_DATA__">`).
pub fn next_data(html: &str) -> Option<Value> {
    let body = search(html, &[r#"(?s)<script\b[^>]*\bid=["']__NEXT_DATA__["'][^>]*>(.*?)</script>"#])?;
    serde_json::from_str(&body).ok()
}

/// A JSON value as a string (numbers included).
pub fn jstring(v: &Value) -> Option<String> {
    match v {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

// --- KVS (Kernel Video Sharing) player, as yt-dlp's generic `_extract_kvs` ---

fn rx(p: &str) -> Regex {
    Regex::new(p).expect("valid regex")
}

/// The KVS player's `flashvars` object (`var flashvars = { key: 'value', ... };`) as key/value pairs.
pub fn kvs_flashvars(page: &str) -> Option<HashMap<String, String>> {
    let start = rx(r"(?s)<script\b[^>]*>.*?var\s+flashvars\s*=\s*\{").find(page)?.end();
    let end = start + page[start..].find("};")?;
    let body = &page[start..end];
    let mut out = HashMap::new();
    for c in rx(r#"(?s)(\w+)\s*:\s*(?:'((?:[^'\\]|\\.)*)'|"((?:[^"\\]|\\.)*)"|(-?[\d.]+|true|false|null))"#).captures_iter(body) {
        let v = c.get(2).or(c.get(3)).or(c.get(4)).map(|m| m.as_str()).unwrap_or("");
        out.insert(c[1].to_string(), v.replace("\\/", "/").replace("\\'", "'"));
    }
    Some(out)
}

/// The files a KVS player page offers (`video_url`, `video_alt_url<n>`, unscrambled), and the flashvars.
pub fn kvs_formats(page: &str, page_url: &str) -> (Vec<Format>, HashMap<String, String>) {
    let Some(vars) = kvs_flashvars(page) else { return (Vec::new(), HashMap::new()) };
    let license = vars.get("license_code").cloned().unwrap_or_default();
    let mut keys: Vec<&String> = vars.keys().filter(|k| rx(r"^video_(?:url|alt_url\d*)$").is_match(k)).collect();
    keys.sort();
    let mut formats = Vec::new();
    for key in keys {
        let v = &vars[key];
        if !v.contains("/get_file/") {
            continue;
        }
        let Some(real) = kvs_real_url(v, &license) else { continue };
        let real = url_join(page_url, &real);
        let fid = vars.get(&format!("{key}_text")).cloned().unwrap_or_else(|| key.clone());
        let mut f = Format::http(&fid, &real, "mp4").header("Referer", page_url);
        f.height = height_of(&fid).or_else(|| search(&real, &[r"_(\d{3,4})p?\.mp4"]).and_then(|h| h.parse().ok()));
        if f.height.is_none() {
            f.preference = Some(1);
        }
        formats.push(f);
    }
    (formats, vars)
}

/// The digits the KVS player derives from its license code (yt-dlp's `_kvs_get_license_token`).
fn kvs_license_token(license_code: &str) -> Option<Vec<u32>> {
    let code = license_code.replace('$', "");
    let values: Vec<u32> = code.chars().map(|c| c.to_digit(10)).collect::<Option<_>>()?;
    let modl = code.replace('0', "1");
    let center = modl.len() / 2;
    let front: u128 = modl.get(..center + 1)?.parse().ok()?;
    let back: u128 = modl.get(center..)?.parse().ok()?;
    let diff = (4 * front.abs_diff(back)).to_string();
    let modl: String = diff.chars().take(center + 1).collect();
    let mut out = Vec::new();
    for (index, cur) in modl.chars().enumerate() {
        let cur = cur.to_digit(10)?;
        for offset in 0..4 {
            out.push((values.get(index + offset)? + cur) % 10);
        }
    }
    Some(out)
}

/// A KVS `function/0/<url>` link with its hash put back in order (yt-dlp's `_kvs_get_real_url`); others unchanged.
fn kvs_real_url(video_url: &str, license_code: &str) -> Option<String> {
    let Some(rest) = video_url.strip_prefix("function/0/") else { return Some(video_url.to_string()) };
    let token = kvs_license_token(license_code)?;
    let mut u = url::Url::parse(rest).ok()?;
    let mut parts: Vec<String> = u.path().split('/').map(str::to_string).collect();
    const LEN: usize = 32;
    let hash: Vec<char> = parts.get(3)?.chars().collect();
    if hash.len() < LEN || token.len() < LEN {
        return None;
    }
    let mut idx: Vec<usize> = (0..LEN).collect();
    let mut accum = 0usize;
    for src in (0..LEN).rev() {
        accum += token[src] as usize;
        let dest = (src + accum) % LEN;
        idx.swap(src, dest);
    }
    let fixed: String = idx.iter().map(|&i| hash[i]).chain(hash[LEN..].iter().copied()).collect();
    parts[3] = fixed;
    u.set_path(&parts.join("/"));
    Some(u.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html5_sources_and_heights() {
        let html = r#"<video id="bravoplayer" poster="/p.jpg"><source src="https://x.com/get_file/1/a/1_360p.mp4/?t=1" title="360p" type="video/mp4" />
            <source data-fluid-hd src="https://x.com/get_file/1/b/1.mp4/?t=2" title="720p" type="video/mp4" />
            <source src="//x.com/m.m3u8" type="application/x-mpegURL"/></video>"#;
        let (f, poster) = html5_formats("https://x.com/videos/a/", html);
        assert_eq!(poster.as_deref(), Some("https://x.com/p.jpg"));
        assert_eq!(f.len(), 3);
        assert_eq!((f[0].format_id.as_str(), f[0].height), ("360p", Some(360)));
        assert_eq!(f[1].height, Some(720));
        assert_eq!(f[2].url, "https://x.com/m.m3u8");
        assert_eq!(height_of("mp4_480"), Some(480));
        assert_eq!(height_of("hd"), None);
        assert_eq!(strip_tags("<b>a</b>\n  <i>b</i>"), "a b");
    }

    #[test]
    fn kvs_reads_flashvars() {
        let page = "<script>var flashvars = { video_id: '15658', license_code: '$536403617696893', video_url: 'https://www.sunporno.com/get_file/3/5ed7/15000/15658/15658.mp4/?v-acctoken=N', video_url_text: '480p' };</script>";
        let (f, vars) = kvs_formats(page, "https://www.sunporno.com/v/15658/x/");
        assert_eq!(vars.get("video_id").map(String::as_str), Some("15658"));
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].height, Some(480));
    }
}
