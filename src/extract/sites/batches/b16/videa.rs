//! Videa (`videa.hu`, `videakid.hu`): video pages (`/videok/.../<slug>-<id>`) and the player (`/player?v=<id>`,
//! `/player/v/<id>`). The player page's `_xt` nonce, unscrambled with the player's static secret, signs the
//! `/player/xml` request; its answer is base64 RC4 (key: the nonce's second half, our random seed and the
//! `x-videa-xs` response header) over the XML that lists the sources, as the web player does it.

use crate::extract::util::{base64_decode, html_unescape, url_join};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use regex::Regex;
use std::sync::OnceLock;

const STATIC_SECRET: &str = "xHb0ZvME5q8CBcoQi6AngerDu3FGO9fkUlwPmLVY_RTzj2hJIS4NasXWKy1td7p";

fn video_id(url: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"^https?://videa(?:kid)?\.hu/(?:videok/(?:[^/]+/)*[^?#&]+-|(?:videojs_)?player\?.*?\bv=|player/v/)([^?#&]+)").unwrap()
    });
    re.captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn rc4(data: &[u8], key: &[u8]) -> Vec<u8> {
    let mut s: Vec<u8> = (0..=255).collect();
    let mut j = 0usize;
    for i in 0..256 {
        j = (j + s[i] as usize + key[i % key.len()] as usize) % 256;
        s.swap(i, j);
    }
    let (mut i, mut j) = (0usize, 0usize);
    data.iter()
        .map(|b| {
            i = (i + 1) % 256;
            j = (j + s[i] as usize) % 256;
            s.swap(i, j);
            b ^ s[(s[i] as usize + s[j] as usize) % 256]
        })
        .collect()
}

/// The 32-character token hidden in the player's `_xt` nonce.
fn unscramble(nonce: &str) -> Option<String> {
    let chars: Vec<char> = nonce.chars().collect();
    if chars.len() < 64 {
        return None;
    }
    let (l, s) = (&chars[..32], &chars[32..]);
    let mut out = String::new();
    for i in 0..32 {
        let pos = STATIC_SECRET.find(l[i])? as i64;
        // Python's `s[i - (pos - 31)]`: a negative index counts from the end.
        let idx = i as i64 - (pos - 31);
        let idx = if idx < 0 { idx + s.len() as i64 } else { idx };
        out.push(*s.get(idx as usize)?);
    }
    Some(out)
}

fn random_seed() -> String {
    const ALPHA: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let mut x = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(7) | 1;
    (0..8)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            ALPHA[(x % ALPHA.len() as u64) as usize] as char
        })
        .collect()
}

fn attr<'a>(n: &roxmltree::Node<'a, 'a>, name: &str) -> Option<String> {
    n.attribute(name).map(str::to_string)
}

fn child_text(n: &roxmltree::Node, name: &str) -> Option<String> {
    n.children().find(|c| c.has_tag_name(name)).and_then(|c| c.text()).map(|t| t.trim().to_string()).filter(|t| !t.is_empty())
}

fn abs(u: &str) -> String {
    if u.starts_with("//") { format!("https:{u}") } else { u.to_string() }
}

/// The media in the player's XML answer.
fn parse_info(xml: &str, id: &str, page: &str) -> Result<Media> {
    let doc = roxmltree::Document::parse(xml).map_err(|e| ExtractError::parse(format!("Videa: unreadable player answer ({e})")))?;
    let root = doc.root_element();
    let Some(video) = root.children().find(|c| c.has_tag_name("video")) else {
        let err = child_text(&root, "error").unwrap_or_else(|| "this video is not available".into());
        return Err(ExtractError::unavailable(format!("Videa: {err}")));
    };
    let sources = root.children().find(|c| c.has_tag_name("video_sources")).ok_or_else(|| ExtractError::unavailable("Videa: no sources"))?;
    let hashes = root.children().find(|c| c.has_tag_name("hash_values"));
    let mut formats = Vec::new();
    for s in sources.children().filter(|c| c.has_tag_name("video_source")) {
        let (Some(u), Some(name)) = (s.text().map(str::trim).filter(|t| !t.is_empty()), attr(&s, "name")) else { continue };
        let mut u = abs(u);
        let hash = hashes.as_ref().and_then(|h| child_text(h, &format!("hash_value_{name}")));
        if let (Some(h), Some(exp)) = (hash, attr(&s, "exp")) {
            u.push(if u.contains('?') { '&' } else { '?' });
            u.push_str(&format!("md5={h}&expires={exp}"));
        }
        let ext = if u.contains(".m3u8") { "m3u8" } else { "mp4" };
        let mut f = if ext == "m3u8" { Format::hls(&name, &u) } else { Format::http(&name, &u, "mp4") };
        f.width = attr(&s, "width").and_then(|w| w.parse().ok());
        f.height = attr(&s, "height").and_then(|w| w.parse().ok());
        if let Some(c) = attr(&s, "codecs") {
            let (v, a) = crate::extract::util::split_codecs(&c);
            f.vcodec = v;
            f.acodec = a;
        }
        formats.push(f);
    }
    let title = child_text(&video, "title").ok_or_else(|| ExtractError::parse("Videa: the answer has no title"))?;
    Ok(Media {
        id: id.to_string(),
        title,
        extractor: "Videa".into(),
        webpage_url: page.to_string(),
        thumbnail: child_text(&video, "poster_src").map(|p| abs(&p)),
        duration: child_text(&video, "duration").and_then(|d| d.parse().ok()),
        age_limit: child_text(&video, "is_adult_content").map(|a| if a == "1" { 18 } else { 0 }),
        formats,
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http.get_text(url, &[]).await?;
    let (player_url, player_page) = if url.contains("videa.hu/player") || url.contains("videakid.hu/player") {
        (url.to_string(), page)
    } else {
        static IFRAME: OnceLock<Regex> = OnceLock::new();
        let re = IFRAME.get_or_init(|| Regex::new(r#"<iframe[^>]*?src="(/player\?[^"]+)""#).unwrap());
        let src = re.captures(&page).map(|c| html_unescape(&c[1])).ok_or_else(|| ExtractError::unavailable("Videa: no player on this page"))?;
        let p = url_join(url, &src);
        let (_, pp) = http.get_text(&p, &[("Referer", url)]).await?;
        (p, pp)
    };
    static XT: OnceLock<Regex> = OnceLock::new();
    let nonce = XT
        .get_or_init(|| Regex::new(r#"_xt\s*=\s*"([^"]+)""#).unwrap())
        .captures(&player_page)
        .map(|c| c[1].to_string())
        .ok_or_else(|| ExtractError::parse("Videa: the player has no nonce"))?;
    let token = unscramble(&nonce).ok_or_else(|| ExtractError::parse("Videa: unexpected player nonce"))?;
    let seed = random_seed();
    let mut xml_url = url::Url::parse("https://videa.hu/player/xml").unwrap();
    {
        let mut q = xml_url.query_pairs_mut();
        if let Ok(p) = url::Url::parse(&player_url) {
            for (k, v) in p.query_pairs() {
                q.append_pair(&k, &v);
            }
        }
        if !player_url.contains("v=") && !player_url.contains("f=") {
            q.append_pair("v", &id);
        }
        q.append_pair("_s", &seed);
        q.append_pair("_t", &token[..16]);
    }
    let resp = http
        .client()
        .get(xml_url.as_str())
        .header("User-Agent", &http.user_agent)
        .header("Referer", &player_url)
        .send()
        .await
        .map_err(|e| ExtractError::new("NETWORK", format!("Videa: {e}")))?;
    if !resp.status().is_success() {
        return Err(ExtractError::new("HTTP_STATUS", format!("Videa: the player answered {}", resp.status())));
    }
    let xs = resp.headers().get("x-videa-xs").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    let body = resp.text().await.map_err(|e| ExtractError::new("NETWORK", format!("Videa: {e}")))?;
    let xml = if body.trim_start().starts_with("<?xml") {
        body
    } else {
        let raw = base64_decode(body.trim()).ok_or_else(|| ExtractError::parse("Videa: unreadable player answer"))?;
        let key = format!("{}{seed}{xs}", &token[16..]);
        String::from_utf8(rc4(&raw, key.as_bytes())).map_err(|_| ExtractError::parse("Videa: could not decrypt the player answer"))?
    };
    let m = parse_info(&xml, &id, url)?;
    if m.formats.is_empty() {
        return Err(ExtractError::unavailable("Videa: this video has no sources"));
    }
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(video_id("http://videa.hu/videok/allatok/az-orult-kigyasz-285-kigyot-kigyo-8YfIAjxwWGwT8HVQ").as_deref(), Some("8YfIAjxwWGwT8HVQ"));
        assert_eq!(video_id("http://videa.hu/videok/origo/jarmuvek/supercars-elozes-jAHDWfWSJH5XuFhH").as_deref(), Some("jAHDWfWSJH5XuFhH"));
        assert_eq!(video_id("http://videa.hu/player?v=8YfIAjxwWGwT8HVQ").as_deref(), Some("8YfIAjxwWGwT8HVQ"));
        assert_eq!(video_id("http://videa.hu/player/v/8YfIAjxwWGwT8HVQ?autoplay=1").as_deref(), Some("8YfIAjxwWGwT8HVQ"));
        assert_eq!(video_id("https://videakid.hu/player?v=8YfIAjxwWGwT8HVQ").as_deref(), Some("8YfIAjxwWGwT8HVQ"));
        assert!(!matches("https://videa.hu/"));
    }

    #[test]
    fn rc4_and_nonce() {
        // RC4 test vector: key "Key", plaintext "Plaintext".
        assert_eq!(rc4(b"Plaintext", b"Key"), vec![0xBB, 0xF3, 0x16, 0xE8, 0xD9, 0x40, 0xAF, 0x0A, 0xD3]);
        assert_eq!(rc4(&rc4(b"abc", b"k"), b"k"), b"abc");
        let t = unscramble("63D356qVrQ9VgTnFFFne2wTR_WlGzWstekYbCwSVSouFNYXIzkBUyz1oo8naNAKV").unwrap();
        assert_eq!(t.chars().count(), 32);
        assert!(unscramble("short").is_none());
        let seed = random_seed();
        assert_eq!(seed.len(), 8);
        assert!(seed.chars().all(|c| c.is_ascii_alphanumeric()));
    }

    #[test]
    fn xml_answer() {
        let xml = r#"<?xml version="1.0"?><videa_video><video><title>Az őrült kígyász</title><duration>207</duration>
            <poster_src>//videa.hu/static/p.jpg</poster_src><is_adult_content>0</is_adult_content></video>
            <video_sources><video_source name="360p" width="640" height="360" exp="1700000000">//videa.hu/a.mp4</video_source></video_sources>
            <hash_values><hash_value_360p>abc</hash_value_360p></hash_values></videa_video>"#;
        let m = parse_info(xml, "x", "https://videa.hu/player?v=x").unwrap();
        assert_eq!(m.title, "Az őrült kígyász");
        assert_eq!(m.formats[0].url, "https://videa.hu/a.mp4?md5=abc&expires=1700000000");
        assert_eq!(m.formats[0].height, Some(360));
        assert_eq!(m.age_limit, Some(0));
        let err = parse_info("<videa_video><error>Nincs ilyen</error></videa_video>", "x", "u").unwrap_err();
        assert_eq!(err.code, "VIDEO_UNAVAILABLE");
    }
}
