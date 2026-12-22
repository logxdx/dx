//! Helpers the adult-video sites of this batch share: cached regexes, the age-gate cookies sent next to the user's
//! own, the media skeleton, heights read from format names, and the KVS player's link unscrambling (ThisVid).

use crate::extract::util::html_unescape;
use crate::extract::{ExtractError, Http, Media, Result};
use regex::Regex;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

/// `pattern` compiled once per process.
pub fn rx(pattern: &str) -> Regex {
    static CACHE: OnceLock<Mutex<HashMap<String, Regex>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut c = cache.lock().unwrap_or_else(|e| e.into_inner());
    c.entry(pattern.to_string()).or_insert_with(|| Regex::new(pattern).expect("b06 pattern")).clone()
}

/// The first capture group of the first of `patterns` that matches `text`.
pub fn search(text: &str, patterns: &[&str]) -> Option<String> {
    patterns.iter().find_map(|p| rx(p).captures(text).and_then(|c| c.get(1)).map(|m| m.as_str().to_string()))
}

/// Like [`search`], the HTML tags stripped, entities decoded and whitespace collapsed (yt-dlp's `clean_html`).
pub fn search_clean(text: &str, patterns: &[&str]) -> Option<String> {
    search(text, patterns).map(|s| clean_html(&s)).filter(|s| !s.is_empty())
}

/// Text of an HTML fragment: tags dropped, entities decoded, whitespace collapsed.
pub fn clean_html(s: &str) -> String {
    let s = rx(r"(?i)<br\s*/?>").replace_all(s, "\n");
    let s = rx(r"(?s)<[^>]*>").replace_all(&s, "");
    let s = html_unescape(&s);
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `1,234` / `1.234` / `1 234` as a number (yt-dlp's `str_to_int`).
pub fn str_to_int(s: &str) -> Option<u64> {
    let d: String = s.chars().filter(|c| c.is_ascii_digit()).collect();
    d.parse().ok()
}

/// `12.5K` / `1.2M` / `1,234` (yt-dlp's `parse_count`).
pub fn parse_count(s: &str) -> Option<u64> {
    let s = s.trim().replace([',', ' '], "");
    let (num, mul) = match s.chars().last()? {
        'k' | 'K' => (&s[..s.len() - 1], 1e3),
        'm' | 'M' => (&s[..s.len() - 1], 1e6),
        'b' | 'B' => (&s[..s.len() - 1], 1e9),
        _ => (s.as_str(), 1.0),
    };
    num.parse::<f64>().ok().map(|n| (n * mul).round() as u64)
}

/// The height a format name or link carries (`720p`, `1080P_4000K`, `480`).
pub fn height_of(s: &str) -> Option<u32> {
    search(s, &[r"(?i)(?:^|[^\d])(\d{3,4})p", r"^(\d{3,4})$"]).and_then(|h| h.parse().ok())
}

/// The Cookie header for `url`: the user's cookies for it (from `--cookies`) and `extra` (`name=value; ...`) after
/// them, the site's age-gate answer.
pub fn cookies_with(http: &Http, url: &str, extra: &str) -> String {
    match http.cookie_header(url) {
        Some(c) if !c.is_empty() => format!("{c}; {extra}"),
        _ => extra.to_string(),
    }
}

/// A media item with the fields every site here fills; age-restricted, as all of them are.
pub fn media(extractor: &str, id: &str, title: &str, webpage_url: &str) -> Media {
    Media {
        id: id.to_string(),
        title: title.to_string(),
        extractor: extractor.to_string(),
        webpage_url: webpage_url.to_string(),
        age_limit: Some(18),
        ..Default::default()
    }
}

/// A national block page served in place of the site (some ISPs answer plain-http requests with one).
pub fn check_isp_block(site: &str, page: &str) -> Result<()> {
    if page.len() < 2000 && (page.contains("airtel.in/dot") || page.contains("blocked as per") || page.contains("Department of Telecommunications")) {
        return Err(ExtractError::new("GEO_BLOCKED", format!("{site}: the network here blocks this site")));
    }
    Ok(())
}

/// A Cloudflare "Just a moment..." page that came back with a success status.
pub fn check_challenge(site: &str, page: &str) -> Result<()> {
    if page.contains("<title>Just a moment...</title>") || page.contains("challenges.cloudflare.com/cdn-cgi/challenge-platform") {
        return Err(ExtractError::blocked(site));
    }
    Ok(())
}

/// GET a page (final URL, body), a bot check or a national block page turned into the matching error.
pub async fn fetch(http: &Http, site: &str, url: &str, headers: &[(&str, &str)]) -> Result<(String, String)> {
    let (final_url, page) = http.get_text(url, headers).await?;
    check_challenge(site, &page)?;
    check_isp_block(site, &page)?;
    Ok((final_url, page))
}

/// GET a page with an age-gate cookie (`age`, `name=value; ...`) next to the user's. A site that moves the visitor
/// to a sister domain (`you-porn.com`, `redtube.net`) loses the cookie on that hop, so the page is then asked of
/// that domain directly.
pub async fn fetch_age(http: &Http, site: &str, url: &str, age: &str, headers: &[(&str, &str)]) -> Result<(String, String)> {
    let get = |u: String| async move {
        let cookie = cookies_with(http, &u, age);
        let mut h: Vec<(&str, &str)> = headers.to_vec();
        h.push(("Cookie", &cookie));
        http.get_text(&u, &h).await
    };
    let (mut final_url, mut page) = get(url.to_string()).await?;
    if crate::extract::util::host(&final_url) != crate::extract::util::host(url) {
        (final_url, page) = get(final_url.clone()).await?;
    }
    check_challenge(site, &page)?;
    check_isp_block(site, &page)?;
    Ok((final_url, page))
}

/// [`html_unescape`] plus the HTML5 named entities these sites put in titles (`&comma;`, `&period;`, ...).
pub fn unescape(s: &str) -> String {
    let s = html_unescape(s);
    if !s.contains('&') {
        return s;
    }
    [
        ("&comma;", ","), ("&period;", "."), ("&colon;", ":"), ("&semi;", ";"), ("&excl;", "!"), ("&quest;", "?"),
        ("&lpar;", "("), ("&rpar;", ")"), ("&lsqb;", "["), ("&rsqb;", "]"), ("&num;", "#"), ("&percnt;", "%"),
        ("&plus;", "+"), ("&equals;", "="), ("&sol;", "/"), ("&ast;", "*"), ("&commat;", "@"), ("&dollar;", "$"),
        ("&hyphen;", "-"), ("&lowbar;", "_"), ("&verbar;", "|"), ("&apos;", "'"), ("&rsquo;", "\u{2019}"),
        ("&lsquo;", "\u{2018}"), ("&ldquo;", "\u{201c}"), ("&rdquo;", "\u{201d}"), ("&hellip;", "\u{2026}"),
        ("&ndash;", "\u{2013}"), ("&mdash;", "\u{2014}"),
    ]
    .iter()
    .fold(s, |acc, (k, v)| acc.replace(k, v))
}

/// The page's JSON-LD `VideoObject`, if it has one.
pub fn ld_video(page: &str) -> Option<serde_json::Value> {
    crate::extract::util::json_ld(page)
        .into_iter()
        .find(|v| v["@type"].as_str().is_some_and(|t| t.eq_ignore_ascii_case("VideoObject")))
}

/// Fills `m`'s empty fields from a JSON-LD `VideoObject` (yt-dlp's `_search_json_ld` merged under the page's own).
pub fn merge_ld(m: &mut Media, ld: &serde_json::Value) {
    use crate::extract::util::{jstr, parse_duration, unix_from_iso, date_from_unix};
    if m.title.is_empty() {
        if let Some(t) = jstr(ld, &["name"]) {
            m.title = unescape(&t);
        }
    }
    if m.description.is_none() {
        m.description = jstr(ld, &["description"]).map(|d| unescape(&d)).filter(|d| !d.is_empty());
    }
    if m.duration.is_none() {
        m.duration = jstr(ld, &["duration"]).and_then(|d| parse_duration(&d));
    }
    if m.timestamp.is_none() {
        m.timestamp = jstr(ld, &["uploadDate"]).and_then(|d| unix_from_iso(&d));
    }
    if m.upload_date.is_none() {
        m.upload_date = m.timestamp.map(date_from_unix);
    }
    if m.thumbnail.is_none() {
        m.thumbnail = ld["thumbnailUrl"].as_str().or(ld["thumbnailUrl"][0].as_str()).map(str::to_string);
    }
    if m.uploader.is_none() {
        m.uploader = jstr(ld, &["author", "name"]).or_else(|| jstr(ld, &["author"])).map(|a| unescape(&a));
    }
    if m.view_count.is_none() {
        m.view_count = ld["interactionStatistic"]
            .as_array()
            .into_iter()
            .flatten()
            .chain(std::iter::once(&ld["interactionStatistic"]))
            .find(|s| s["interactionType"].to_string().contains("WatchAction"))
            .and_then(|s| s["userInteractionCount"].as_u64().or_else(|| s["userInteractionCount"].as_str().and_then(str_to_int)))
            .or_else(|| ld["interactionCount"].as_str().and_then(str_to_int));
    }
}

/// The files behind an Aylo player's `mediaDefinitions` (YouPorn, RedTube): each `hls`/`mp4` entry without a
/// quality points at a JSON list of the real ones, which are read in turn. `base` resolves relative links.
pub async fn aylo_formats(http: &Http, defs: &serde_json::Value, base: &str, headers: &[(&str, &str)]) -> Vec<crate::extract::Format> {
    use crate::extract::util::url_join;
    use crate::extract::Format;
    let quality = |d: &serde_json::Value| -> Option<u32> {
        d["quality"].as_u64().map(|q| q as u32).or_else(|| d["quality"].as_str().and_then(|q| q.parse().ok()))
    };
    let mut items: Vec<serde_json::Value> = Vec::new();
    for d in defs.as_array().into_iter().flatten() {
        let Some(u) = d["videoUrl"].as_str().filter(|u| !u.is_empty()) else { continue };
        let u = url_join(base, u);
        let format = d["format"].as_str().unwrap_or("");
        if format == "hls" && quality(d).is_none() || format == "mp4" && quality(d).is_none() {
            if let Ok(serde_json::Value::Array(more)) = http.get_json(&u, headers).await {
                items.extend(more);
            }
        } else {
            let mut d = d.clone();
            d["videoUrl"] = serde_json::Value::String(u);
            items.push(d);
        }
    }
    let mut formats: Vec<Format> = Vec::new();
    for d in &items {
        let Some(u) = d["videoUrl"].as_str().filter(|u| u.starts_with("http")) else { continue };
        if formats.iter().any(|f| f.url == u) {
            continue;
        }
        let q = quality(d);
        if d["format"] == "hls" || crate::extract::util::url_ext(u).as_deref() == Some("m3u8") {
            formats.push(Format::hls(&q.map(|q| format!("hls-{q}p")).unwrap_or_else(|| "hls".into()), u));
            continue;
        }
        let bitrate = search(u, &[r"\d{3,4}[pP]_(\d+)[kK]_\d+"]).and_then(|b| b.parse::<f64>().ok());
        let height = q.or_else(|| height_of(u));
        let id = match (height, bitrate) {
            (Some(h), Some(b)) => format!("{h}p-{b}k"),
            (Some(h), None) => format!("{h}p"),
            _ => "mp4".into(),
        };
        let mut f = Format::http(&id, u, "mp4");
        f.height = height;
        f.tbr = bitrate;
        f.filesize = d["videoSize"].as_u64().or_else(|| d["videoSize"].as_str().and_then(|s| s.parse().ok()));
        formats.push(f);
    }
    formats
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

/// The files a KVS player page offers (`video_url`, `video_alt_url<n>` in its flashvars, unscrambled), as yt-dlp's
/// generic `_extract_kvs`, and the flashvars themselves.
pub fn kvs_formats(page: &str, page_url: &str) -> (Vec<crate::extract::Format>, HashMap<String, String>) {
    use crate::extract::Format;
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
        let real = crate::extract::util::url_join(page_url, &real);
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
pub fn kvs_license_token(license_code: &str) -> Option<Vec<u32>> {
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
pub fn kvs_real_url(video_url: &str, license_code: &str) -> Option<String> {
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
    fn counts_and_heights() {
        assert_eq!(str_to_int("1,234,567"), Some(1234567));
        assert_eq!(parse_count("12.5K"), Some(12500));
        assert_eq!(parse_count("1,024"), Some(1024));
        assert_eq!(height_of("1080P_4000K_109285532.mp4"), Some(1080));
        assert_eq!(height_of("720p"), Some(720));
        assert_eq!(height_of("480"), Some(480));
        assert_eq!(height_of("hls"), None);
    }

    #[test]
    fn clean() {
        assert_eq!(clean_html("<a href=x>Foo &amp; <b>bar</b></a>\n  baz"), "Foo & bar baz");
    }

    #[test]
    fn kvs_unscrambles() {
        // The license token from a KVS page and its known result (checked against yt-dlp's code).
        let t = kvs_license_token("$535169314523961").unwrap();
        assert_eq!(
            t,
            [6, 4, 6, 2, 8, 0, 6, 1, 0, 6, 1, 4, 0, 5, 8, 2, 3, 6, 0, 8, 0, 4, 2, 5, 1, 9, 2, 3, 9, 2, 3, 0]
        );
        let u = "function/0/https://example.com/get_file/1/0123456789abcdef0123456789abcdef/1000/1000/1000.mp4/";
        assert_eq!(
            kvs_real_url(u, "$535169314523961").unwrap(),
            "https://example.com/get_file/1/bca80f43c4b5227e9ed36adf97610815/1000/1000/1000.mp4/"
        );
        assert_eq!(kvs_real_url("https://x/y.mp4", "$1").unwrap(), "https://x/y.mp4");
    }

    #[test]
    fn flashvars() {
        let page = "<script type=\"text/javascript\">\nvar flashvars = {\n video_id: '3533241', license_code: '$5351', video_url: 'function/0/https://thisvid.com/get_file/1/abc/', video_url_text: '480p', rnd: 17};\n</script>";
        let f = kvs_flashvars(page).unwrap();
        assert_eq!(f["video_id"], "3533241");
        assert_eq!(f["video_url_text"], "480p");
        assert_eq!(f["rnd"], "17");
    }
}
