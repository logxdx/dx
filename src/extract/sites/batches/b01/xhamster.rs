//! xHamster (`xhamster.com/videos/<slug>-<id>`, `/movies/<id>/<slug>.html`, the mirror domains, `xembed.php?video=`
//! embeds, `/users/<name>` and `/creators/<name>` pages), as yt-dlp's XHamster extractors: the page's
//! `window.initials` holds the player's sources, whose links are scrambled the way the site's own player unscrambles
//! them (a custom base 64 and a seeded byte generator).

use crate::extract::util::{html_unescape, host, jnum, jstr, path_parts, query_param, url_join};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

// From the player's configuration (yt-dlp's `_TABLE`, `_KEY`, `_ORDER`).
const TABLE: &[u8] = b"mK5kEwoGMevnTQcqLdYz-jt394J6xy_10hSIPAROBW8lCUrZiHVDp2gNufsbX7aF";
const KEY: u32 = 1237489019;
const ORDER: [u8; 6] = [4, 5, 1, 0, 2, 3];

fn xh_host(url: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"^(?:[^.]+\.)*(?:xhamster\.(?:com|one|desi)|xhms\.pro|xhamster\d+\.(?:com|desi)|xhday\.com|xhvid\.com)$").unwrap()
    });
    let h = url::Url::parse(url).ok().and_then(|u| u.host_str().map(str::to_ascii_lowercase)).unwrap_or_default();
    re.is_match(&h)
}

enum Kind {
    Video(String),
    Embed(String),
    User { users: bool, name: String },
}

fn kind(url: &str) -> Option<Kind> {
    if !xh_host(url) {
        return None;
    }
    let p = path_parts(url);
    match p.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["movies", id, slug, ..] if slug.ends_with(".html") && id.bytes().all(|b| b.is_ascii_alphanumeric()) => Some(Kind::Video(id.to_string())),
        ["videos", slug, ..] => {
            let id = slug.rsplit_once('-')?.1;
            (!id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric())).then(|| Kind::Video(id.to_string()))
        }
        ["xembed.php"] => query_param(url, "video").filter(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit())).map(Kind::Embed),
        ["users", name, ..] => Some(Kind::User { users: true, name: name.to_string() }),
        ["creators", name, ..] => Some(Kind::User { users: false, name: name.to_string() }),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// The site's player's pseudo-random byte stream (yt-dlp's `_ByteGenerator`).
struct ByteGen {
    algo: u8,
    s: u32,
}

impl ByteGen {
    fn next(&mut self) -> u8 {
        let s = self.s;
        let out: u64 = match self.algo {
            0 => {
                let s = s.wrapping_add(0x8164d35d);
                self.s = s;
                let e = (s ^ (s >> 15)).wrapping_mul(0x37c82373);
                let e = (e ^ (e >> 13)).wrapping_mul(0x0a4955d1);
                (e ^ (e >> 16)) as u64
            }
            1 => {
                let s = s.wrapping_mul(0xc2569a5d).wrapping_add(0x0299b133);
                self.s = s;
                ((s ^ (s >> 17)) >> (((s >> 28) + 8) % 32)) as u64
            }
            2 => {
                let s = s.wrapping_add(0x697d0bb7);
                self.s = s;
                let e = s ^ (s << 7);
                ((e ^ (e >> 11)).wrapping_mul(0xfb43a483) >> 19) as u64
            }
            3 => {
                let s = s.wrapping_add(0xe5939839);
                self.s = s;
                let e = (s.rotate_left(11) ^ s).wrapping_add(0x2965c351);
                ((e ^ (e >> 12)).wrapping_mul(0x0228ce65) >> 21) as u64
            }
            4 => {
                let s = s.wrapping_mul(0xaadad1e9).wrapping_add(0xec5e86a1);
                self.s = s;
                (s ^ (s >> 13)).rotate_left((32 - (s >> 27)) % 32) as u64
            }
            _ => {
                let s = s.wrapping_add(0xa645b893);
                self.s = s;
                let e = s.wrapping_mul(0x6a077c9d);
                let e = (e ^ (e >> 16)).wrapping_mul(0xd6ea4269);
                (((e ^ (e >> 12)) as u64) + (s >> 7) as u64) >> 8
            }
        };
        (out & 0xff) as u8
    }
}

/// A player source link from its scrambled form.
fn decipher(s: &str) -> Option<String> {
    let val = |c: u8| TABLE.iter().position(|t| *t == c).map(|p| p as u32);
    let mut bytes = Vec::new();
    for group in s.as_bytes().chunks(4) {
        let mut n = 0u32;
        for i in 0..4 {
            n = n * 64 + val(*group.get(i).unwrap_or(&TABLE[0]))?;
        }
        let b = n.to_be_bytes();
        bytes.extend_from_slice(&b[1..1 + group.len() - 1]);
    }
    if bytes.len() <= 4 {
        return None;
    }
    let (body, tail) = bytes.split_at(bytes.len() - 4);
    let seed = u32::from_le_bytes(tail.try_into().ok()?) ^ KEY;
    let algo = ORDER[((seed.wrapping_mul(0xe8980ba3) >> 16) % 6) as usize];
    let mut g = ByteGen { algo, s: seed.wrapping_add(KEY) };
    let mut out: Vec<u8> = body.iter().map(|b| b ^ g.next()).collect();
    out.pop();
    let u = String::from_utf8(out).ok()?;
    u.starts_with("http").then_some(u)
}

fn height_of(q: &str) -> Option<u32> {
    let d: String = q.chars().take_while(char::is_ascii_digit).collect();
    (!d.is_empty() && q[d.len()..].starts_with(['p', 'P'])).then(|| d.parse().ok()).flatten()
}

fn initials(html: &str) -> Option<Value> {
    let i = html.find("window.initials")?;
    let rest = &html[i..];
    let at = rest.find('{')?;
    crate::extract::util::json_at(html, i + at)
}

/// The formats in `window.initials`.
fn formats_of(init: &Value, referer: &str) -> Vec<Format> {
    let mut out: Vec<Format> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let video = &init["videoModel"];
    let sizes = &video["sources"]["download"];
    for (fid, list) in video["sources"].as_object().into_iter().flatten() {
        if fid == "download" {
            continue;
        }
        for (q, u) in list.as_object().into_iter().flatten() {
            let Some(u) = u.as_str().filter(|u| u.starts_with("http")) else { continue };
            if !seen.insert(u.to_string()) {
                continue;
            }
            let mut f = Format::http(&format!("{fid}-{q}"), u, "mp4").header("Referer", referer);
            f.height = height_of(q);
            f.filesize = jnum(sizes, &[q, "size"]).map(|x| x as u64);
            out.push(f);
        }
    }
    let xs = &init["xplayerSettings"]["sources"];
    for key in ["url", "fallback"] {
        if let Some(u) = jstr(xs, &["hls", key]).and_then(|s| decipher(&s)) {
            if seen.insert(u.clone()) {
                out.push(Format::hls(&format!("hls-{key}"), &u));
            }
        }
    }
    for (ident, list) in xs["standard"].as_object().into_iter().flatten() {
        for sf in list.as_array().into_iter().flatten() {
            let quality = jstr(sf, &["quality"]).or_else(|| jstr(sf, &["label"])).unwrap_or_default();
            for key in ["url", "fallback"] {
                let Some(u) = jstr(sf, &[key]).and_then(|s| decipher(&s)) else { continue };
                if !seen.insert(u.clone()) {
                    continue;
                }
                let id = if quality.is_empty() { ident.clone() } else { format!("{ident}-{quality}") };
                if u.contains(".m3u8") {
                    out.push(Format::hls(&id, &u));
                    continue;
                }
                let mut f = Format::http(&id, &u, "mp4").header("Referer", referer);
                f.height = height_of(&quality);
                f.vcodec = if u.contains(".av1.") { Some("av1".into()) } else if u.contains(".h264.") { Some("h264".into()) } else { None };
                // AV1 plays in fewer players.
                if f.vcodec.as_deref() == Some("av1") {
                    f.preference = Some(-1);
                }
                out.push(f);
            }
        }
    }
    out
}

async fn video(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    // The mobile site has no player data.
    static MOBILE: OnceLock<Regex> = OnceLock::new();
    let desktop = MOBILE.get_or_init(|| Regex::new(r"^(https?://(?:[^/]+?\.)?)m\.").unwrap()).replace(url, "$1").to_string();
    let (landed, html) = http.get_text(&desktop, &[]).await?;
    static CLOSED: OnceLock<Regex> = OnceLock::new();
    if let Some(c) = CLOSED.get_or_init(|| Regex::new(r#"(?s)<div[^>]+id=["']videoClosed["'][^>]*>(.+?)</div>"#).unwrap()).captures(&html) {
        let msg = Regex::new(r"(?s)<[^>]*>").unwrap().replace_all(&c[1], " ").split_whitespace().collect::<Vec<_>>().join(" ");
        return Err(ExtractError::unavailable(format!("xHamster: {}", html_unescape(&msg))));
    }
    let init = initials(&html).ok_or_else(|| {
        if html.contains("cf-challenge") || html.contains("challenge-platform") {
            ExtractError::blocked("xhamster.com")
        } else {
            ExtractError::parse("xHamster page without player data")
        }
    })?;
    let v = &init["videoModel"];
    let formats = formats_of(&init, &landed);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("xHamster returned no playable source for this video"));
    }
    let author_url = jstr(v, &["author", "pageURL"]);
    let ts = jnum(v, &["created"]).map(|t| t as i64);
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title: jstr(v, &["title"]).unwrap_or_else(|| format!("xHamster video {id}")),
        extractor: "xhamster".into(),
        webpage_url: landed.clone(),
        description: jstr(v, &["description"]).filter(|d| !d.is_empty()),
        uploader: jstr(v, &["author", "name"]),
        uploader_id: author_url.as_deref().and_then(|u| u.rsplit('/').next()).map(str::to_string),
        timestamp: ts,
        upload_date: ts.map(crate::extract::util::date_from_unix),
        thumbnail: jstr(v, &["thumbURL"]),
        duration: jnum(v, &["duration"]),
        view_count: jnum(v, &["views"]).map(|x| x as u64),
        like_count: jnum(v, &["rating", "likes"]).map(|x| x as u64),
        age_limit: Some(18),
        tags: v["categories"].as_array().into_iter().flatten().filter_map(|c| jstr(c, &["name"])).collect(),
        formats,
        ..Default::default()
    }))
}

async fn embed(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let (_, html) = http.get_text(url, &[]).await?;
    let re = Regex::new(&format!(r#"href="(https?://xhamster\.com/(?:movies/{id}/[^"]*\.html|videos/[^/"]*-{id})[^"]*)""#)).unwrap();
    if let Some(c) = re.captures(&html) {
        return Ok(Extracted::Url { url: html_unescape(&c[1]) });
    }
    // The embed player now links through a redirect domain (`rdrfw.com/videos/<slug>-<id>?utm_...`).
    let any = Regex::new(&format!(r##"href="https?://[^"/]+/videos/([^"/?#]*-{id})[?"#]"##)).unwrap();
    if let Some(c) = any.captures(&html) {
        return Ok(Extracted::Url { url: format!("https://xhamster.com/videos/{}", &c[1]) });
    }
    static VARS: OnceLock<Regex> = OnceLock::new();
    let vars = VARS.get_or_init(|| Regex::new(r"(?s)vars\s*:\s*(\{.+?\})\s*,\s*\n").unwrap());
    let v: Value = vars.captures(&html).and_then(|c| serde_json::from_str(&c[1]).ok()).unwrap_or(Value::Null);
    ["downloadLink", "homepageLink", "commentsLink", "shareUrl"]
        .iter()
        .find_map(|k| jstr(&v, &[k]))
        .map(|url| Extracted::Url { url })
        .ok_or_else(|| ExtractError::unavailable(format!("xHamster: embed {id} names no video")))
}

/// The video links of a user's or creator's listing page, and the next page's link.
fn listing(html: &str, base: &str) -> (Vec<String>, Option<String>) {
    static THUMB: OnceLock<Regex> = OnceLock::new();
    static HREF: OnceLock<Regex> = OnceLock::new();
    static NEXT: OnceLock<Regex> = OnceLock::new();
    let thumb = THUMB.get_or_init(|| Regex::new(r#"<a[^>]+class=["'][^"']*\bvideo-thumb__image-container[^>]+>"#).unwrap());
    let href = HREF.get_or_init(|| Regex::new(r#"\bhref=["']([^"']+)["']"#).unwrap());
    let next = NEXT.get_or_init(|| Regex::new(r#"<a[^>]+data-page=["']next[^>]+>"#).unwrap());
    let mut out: Vec<String> = Vec::new();
    for tag in thumb.find_iter(html) {
        let Some(h) = href.captures(tag.as_str()) else { continue };
        let u = url_join(base, &html_unescape(&h[1]));
        if matches!(kind(&u), Some(Kind::Video(_))) && !out.contains(&u) {
            out.push(u);
        }
    }
    let n = next.find(html).and_then(|t| href.captures(t.as_str()).map(|h| url_join(base, &html_unescape(&h[1]))));
    (out, n)
}

async fn user(http: &Http, url: &str, users: bool, name: &str) -> Result<Extracted> {
    let origin = crate::extract::util::origin(url).unwrap_or_else(|| "https://xhamster.com".into());
    let (prefix, suffix) = if users { ("users", "videos") } else { ("creators", "exclusive") };
    let mut next = Some(format!("{origin}/{prefix}/{name}/{suffix}/1"));
    let mut entries = Vec::new();
    let mut pages = 0;
    while let Some(page) = next.take() {
        pages += 1;
        let (_, html) = match http.get_text(&page, &[]).await {
            Ok(x) => x,
            Err(e) if pages == 1 => return Err(e),
            Err(_) => break,
        };
        let (links, n) = listing(&html, &page);
        for u in links {
            let id = match kind(&u) {
                Some(Kind::Video(id)) => id,
                _ => continue,
            };
            if !entries.iter().any(|e: &Entry| e.id.as_deref() == Some(id.as_str())) {
                entries.push(Entry { url: u, id: Some(id), ..Default::default() });
            }
        }
        next = n.filter(|n| *n != page && pages < 200);
    }
    Ok(Extracted::Playlist(Playlist {
        id: name.to_string(),
        title: name.to_string(),
        extractor: "xhamster:user".into(),
        webpage_url: url.to_string(),
        uploader: Some(name.to_string()),
        entries,
    }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Video(id) => video(http, url, &id).await,
        Kind::Embed(id) => embed(http, url, &id).await,
        Kind::User { users, name } => user(http, url, users, &name).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vid(u: &str) -> Option<String> {
        match kind(u) {
            Some(Kind::Video(id)) => Some(id),
            _ => None,
        }
    }

    #[test]
    fn links() {
        assert_eq!(vid("https://xhamster.com/videos/femaleagent-shy-beauty-takes-the-bait-1509445").as_deref(), Some("1509445"));
        assert_eq!(vid("http://xhamster.com/movies/5667973/.html").as_deref(), Some("5667973"));
        assert_eq!(vid("https://it.xhamster.com/movies/7263980/la_mia_vicina.html").as_deref(), Some("7263980"));
        assert_eq!(vid("http://de.xhamster.com/videos/skinny-girl-fucks-herself-hard-in-the-forest-xhnBJZx").as_deref(), Some("xhnBJZx"));
        assert_eq!(vid("https://xhamster20.desi/videos/my-verification-video-scottishmistress23-11937369").as_deref(), Some("11937369"));
        assert_eq!(vid("https://xhvid.com/videos/lk-mm-xhc6wn6").as_deref(), Some("xhc6wn6"));
        assert_eq!(vid("https://m.xhamster.com/videos/cute-teen-jacqueline-solo-masturbation-8559111").as_deref(), Some("8559111"));
        assert!(matches!(kind("http://xhamster.com/xembed.php?video=3328539"), Some(Kind::Embed(_))));
        assert!(matches!(kind("https://xhamster.com/creators/squirt-orgasm-69"), Some(Kind::User { users: false, .. })));
        assert!(matches!(kind("https://xhday.com/users/mobhunter"), Some(Kind::User { users: true, .. })));
        assert!(!matches("https://notxhamster.com/videos/a-1"));
        assert!(!matches("https://xhamster.com/"));
        assert_eq!(height_of("720p"), Some(720));
        assert_eq!(height_of("auto"), None);
    }

    /// Scrambles `plain` the way the site does, for a known seed (the inverse of `decipher`).
    fn scramble(plain: &str, seed: u32) -> String {
        let algo = ORDER[((seed.wrapping_mul(0xe8980ba3) >> 16) % 6) as usize];
        let mut g = ByteGen { algo, s: seed.wrapping_add(KEY) };
        let mut body: Vec<u8> = plain.bytes().chain([0u8]).map(|b| b ^ g.next()).collect();
        body.extend_from_slice(&(seed ^ KEY).to_le_bytes());
        let mut out = String::new();
        for c in body.chunks(3) {
            let mut n = 0u32;
            for i in 0..3 {
                n = (n << 8) | *c.get(i).unwrap_or(&0) as u32;
            }
            for i in 0..=c.len() {
                out.push(TABLE[((n >> (18 - 6 * i)) & 63) as usize] as char);
            }
        }
        out
    }

    #[test]
    fn byte_generator_matches_the_player() {
        // yt-dlp's `_ByteGenerator(algo, 0xdeadbeef + _KEY)`, first 8 bytes of each algorithm.
        let want: [[u8; 8]; 6] = [
            [154, 132, 235, 78, 15, 226, 132, 96],
            [235, 166, 232, 51, 122, 189, 173, 87],
            [0, 173, 128, 25, 52, 140, 99, 213],
            [207, 200, 58, 21, 203, 81, 5, 215],
            [215, 236, 250, 155, 127, 66, 11, 92],
            [48, 192, 130, 103, 134, 174, 112, 223],
        ];
        for (algo, w) in want.iter().enumerate() {
            let mut g = ByteGen { algo: algo as u8, s: 0xdeadbeefu32.wrapping_add(KEY) };
            let got: Vec<u8> = (0..8).map(|_| g.next()).collect();
            assert_eq!(&got[..], &w[..], "algorithm {algo}");
        }
    }

    #[test]
    fn deciphers_every_algorithm() {
        let u = "https://video.xhcdn.com/key=abc/720p.h264.mp4";
        let mut algos = std::collections::HashSet::new();
        for seed in 0..200u32 {
            let seed = seed.wrapping_mul(0x9e3779b9);
            algos.insert(ORDER[((seed.wrapping_mul(0xe8980ba3) >> 16) % 6) as usize]);
            assert_eq!(decipher(&scramble(u, seed)).as_deref(), Some(u), "seed {seed}");
        }
        assert_eq!(algos.len(), 6);
        assert_eq!(decipher("mK5k"), None);
    }
}
