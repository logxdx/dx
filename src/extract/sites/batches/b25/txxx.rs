//! The Txxx family of tube sites (txxx.com/.tube, hclips, hdzog, hotmovs, inporn, privatehomeclips,
//! tubepornclassic, upornia, vjav, vxxx, voyeurhit): `<host>/videos/<id>/<slug>/`, `/video-<id>/`, `/embed/<id>`,
//! through the sites' `videofile.php` and video JSON APIs; and PornTop (`porntop.com/video/<id>/<slug>/`), which puts
//! the same file list in its page. The file links are base64 with some letters swapped for look-alike Cyrillic ones,
//! which the sites' own player undoes in the open.

use super::common::{media, search};
use crate::extract::util::{base64_decode, date_from_unix, html_unescape, jstr, ju64, parse_duration, unix_from_iso, url_join};
use crate::extract::{ExtractError, Extracted, Format, Http, Result};
use serde_json::Value;

const DOMAINS: &[&str] = &[
    "hclips.com",
    "hdzog.com",
    "hdzog.tube",
    "hotmovs.com",
    "hotmovs.tube",
    "inporn.com",
    "privatehomeclips.com",
    "tubepornclassic.com",
    "txxx.com",
    "txxx.tube",
    "upornia.com",
    "upornia.tube",
    "vjav.com",
    "vjav.tube",
    "vxxx.com",
    "voyeurhit.com",
    "voyeurhit.tube",
];

#[derive(Debug, PartialEq)]
enum Kind {
    Txxx { host: String, id: String },
    PornTop { id: String },
}

fn kind(url: &str) -> Option<Kind> {
    let u = url::Url::parse(url).ok()?;
    if !matches!(u.scheme(), "http" | "https") {
        return None;
    }
    let h = u.host_str()?.to_ascii_lowercase();
    let h = h.strip_prefix("www.").unwrap_or(&h).to_string();
    let path = u.path();
    if h == "porntop.com" {
        let id = search(path, &[r"^/video/(\d+)(?:/|$)"])?;
        return Some(Kind::PornTop { id });
    }
    if !DOMAINS.contains(&h.as_str()) {
        return None;
    }
    let id = search(path, &[r"^/(?:videos?[/-]|embed/)(\d+)(?:/|$)"])?;
    Some(Kind::Txxx { host: h, id })
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// The sites' base64: some letters written as look-alike Cyrillic ones, `,` for `/`, `.` for `+`, `~` for `=`.
fn decode_b64(s: &str) -> Option<String> {
    let t: String = s
        .chars()
        .map(|c| match c {
            '\u{0405}' => 'S',
            '\u{0406}' => 'I',
            '\u{0408}' => 'J',
            '\u{0410}' => 'A',
            '\u{0412}' => 'B',
            '\u{0415}' => 'E',
            '\u{041a}' => 'K',
            '\u{041c}' => 'M',
            '\u{041d}' => 'H',
            '\u{041e}' => 'O',
            '\u{0420}' => 'P',
            '\u{0421}' => 'C',
            '\u{0425}' => 'X',
            ',' => '/',
            '.' => '+',
            '~' => '=',
            c => c,
        })
        .collect();
    String::from_utf8(base64_decode(&t)?).ok()
}

/// The formats of a `videofile` list (`[{"format": "_hq.mp4", "video_url": "<b64>"}, ...]`), worst first.
fn formats(host: &str, files: &Value, referer: &str) -> Vec<Format> {
    let mut out = Vec::new();
    for (i, v) in files.as_array().into_iter().flatten().enumerate() {
        let Some(path) = jstr(v, &["video_url"]).and_then(|s| decode_b64(&s)) else { continue };
        let fmt = match &v["format"] {
            Value::Array(a) => a.first().and_then(Value::as_str).map(str::to_string),
            Value::String(s) => Some(s.clone()),
            _ => None,
        };
        let fid = fmt.map(|f| f.trim_start_matches('_').to_string()).unwrap_or_else(|| i.to_string());
        let mut f = Format::http(&fid, &url_join(&format!("https://{host}/"), &path), "mp4").header("Referer", referer);
        f.preference = Some(i as i32);
        out.push(f);
    }
    out
}

async fn txxx(http: &Http, url: &str, host: &str, id: &str) -> Result<Extracted> {
    let headers = [("Referer", url), ("X-Requested-With", "XMLHttpRequest")];
    let files = http.get_json(&format!("https://{host}/api/videofile.php?video_id={id}&lifetime=8640000"), &headers).await?;
    if let Some(e) = jstr(&files, &["error"]) {
        return Err(ExtractError::unavailable(format!("Txxx said: {e}")));
    }
    let n: u64 = id.parse().map_err(|_| ExtractError::unsupported(url))?;
    let slug = format!("{}/{}", 1_000_000 * (n / 1_000_000), 1000 * (n / 1000));
    let info = http
        .get_json(&format!("https://{host}/api/json/video/86400/{slug}/{id}.json"), &headers)
        .await
        .unwrap_or(Value::Null);
    let v = &info["video"];
    let fmts = formats(host, &files, url);
    if fmts.is_empty() {
        return Err(ExtractError::unavailable("Txxx: the video has no files"));
    }
    let mut m = media("Txxx", id, &jstr(v, &["title"]).unwrap_or_else(|| id.to_string()), url);
    m.uploader = jstr(v, &["user", "username"]);
    m.duration = jstr(v, &["duration"]).and_then(|d| parse_duration(&d));
    m.view_count = ju64(v, &["statistics", "viewed"]);
    m.like_count = ju64(v, &["statistics", "likes"]);
    m.thumbnail = jstr(v, &["thumbsrc"]).filter(|t| t.starts_with("http"));
    m.description = jstr(v, &["description"]);
    m.age_limit = Some(18);
    m.formats = fmts;
    Ok(Extracted::Video(m))
}

async fn porntop(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let (_, page) = http.get_text(url, &[]).await?;
    let b64 = search(&page, &[r#"window\.initPlayer\(.*\}\}\},\s*'([^']+)'"#])
        .ok_or_else(|| ExtractError::parse("PornTop: no player data in the page"))?;
    let files: Value = decode_b64(&b64)
        .and_then(|s| serde_json::from_str(&s).ok())
        .ok_or_else(|| ExtractError::parse("PornTop: unreadable player data"))?;
    let fmts = formats("porntop.com", &files, url);
    if fmts.is_empty() {
        return Err(ExtractError::unavailable("PornTop: the video has no files"));
    }
    // `schemaJson = {...}` is JSON-LD built in a script (its duration is a function call), so read its fields one by one.
    let ld = search(&page, &[r"(?s)\bschemaJson\s*=\s*(\{[^<]+?VideoObject[^<]+\});"]).unwrap_or_default();
    let field = |k: &str| search(&ld, &[&format!(r#""{k}"\s*:\s*"((?:[^"\\]|\\.)*)""#)]).map(|s| html_unescape(&s.replace("\\/", "/")));
    let title = field("name").or_else(|| search(&page, &[r"<title>([^<]+)</title>"])).unwrap_or_else(|| id.to_string());
    let mut m = media("PornTop", id, &html_unescape(&title), url);
    m.description = field("description");
    m.thumbnail = field("thumbnailUrl");
    m.uploader = field("author");
    m.duration = search(&ld, &[r#"\}\)\("([\d:]+)"\)"#]).and_then(|d| parse_duration(&d));
    m.timestamp = field("uploadDate").and_then(|d| unix_from_iso(&d));
    m.upload_date = m.timestamp.map(date_from_unix);
    let count = |kind: &str| {
        search(&ld, &[&format!(r#"schema\.org/{kind}'[^}}]*?userInteractionCount'\s*:\s*parseInt\("(\d+)"\)"#)]).and_then(|s| s.parse().ok())
    };
    m.view_count = count("WatchAction");
    m.like_count = count("LikeAction");
    m.tags = field("keywords").map(|k| k.split(',').map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).collect()).unwrap_or_default();
    m.age_limit = Some(18);
    m.formats = fmts;
    Ok(Extracted::Video(m))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Txxx { host, id } => txxx(http, url, &host, &id).await,
        Kind::PornTop { id } => porntop(http, url, &id).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls() {
        let t = |u: &str| kind(u);
        assert_eq!(t("https://txxx.com/videos/16574965/digital-desire-malena-morgan/"), Some(Kind::Txxx { host: "txxx.com".into(), id: "16574965".into() }));
        assert_eq!(t("https://vxxx.com/video-68925/"), Some(Kind::Txxx { host: "vxxx.com".into(), id: "68925".into() }));
        assert_eq!(t("https://inporn.com/video/517897/malena-morgan-solo/"), Some(Kind::Txxx { host: "inporn.com".into(), id: "517897".into() }));
        assert_eq!(t("https://www.hclips.com/embed/6291073"), Some(Kind::Txxx { host: "hclips.com".into(), id: "6291073".into() }));
        assert_eq!(t("https://porntop.com/video/101569/triple-threat/"), Some(Kind::PornTop { id: "101569".into() }));
        assert!(t("https://txxx.com/categories/hd/").is_none());
        assert!(t("https://example.com/videos/1/").is_none());
    }

    #[test]
    fn decoder_and_formats() {
        // From txxx.com's videofile.php for video 16574965.
        let s = "L2dldF9maWxlLzIyLzUxY2Qw\u{041c}m\u{0415}3\u{041c}ThhNmYx\u{041c}mZlOTg4ZW\u{0415}wZDY5Nj\u{0415}2ZG\u{041c}4ZW\u{041c}wNj\u{0415}xOWZhNi8xNjU3ND\u{0410}w\u{041c}\u{0421}8xNjU3NDk2NS8xNjU3NDk2NV9ocS5tcDQvP2Q9Njk0JmJyPT\u{0415}5NSZ0aT0xNzk4\u{041c}D\u{0410}3\u{041c}TU3";
        let d = decode_b64(s).unwrap();
        assert!(d.starts_with("/get_file/22/"), "{d}");
        assert!(d.contains("/16574965_hq.mp4/"), "{d}");
        let f = formats("txxx.com", &json!([{"format": "_lq.mp4", "video_url": s}, {"format": ["_hq.mp4"], "video_url": s}]), "https://txxx.com/videos/1/");
        assert_eq!(f.len(), 2);
        assert_eq!(f[1].format_id, "hq.mp4");
        assert!(f[0].url.starts_with("https://txxx.com/get_file/22/"));
        assert!(f[1].preference > f[0].preference);
    }
}
