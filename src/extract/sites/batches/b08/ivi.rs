//! ivi.ru: videos (`ivi.ru/watch/<id>`, `ivi.ru/watch/<show>/<id>`, `ivi.tv`, the old `video/player?videoId=`)
//! through the "light" API the web player calls (`da.content.get` for site 353, signed with a Blowfish CMAC of the
//! server time and the request body, as the player does), and compilations (`ivi.ru/watch/<show>`, `/season<n>`).
//! Russia only: elsewhere the API answers NotAllowedForLocation (GEO_BLOCKED). DRM-only files are skipped.

use super::common::{cap, search, search_html};
use crate::extract::util::{jstr, ju64, meta};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Thumbnail};
use std::sync::OnceLock;

const LIGHT_URL: &str = "https://api.ivi.ru/light/";
const LIGHT_KEY: [u8; 16] = [0xf1, 0x02, 0x32, 0xb7, 0xbc, 0x5c, 0x7a, 0xe8, 0xf7, 0x96, 0xc1, 0x33, 0x2b, 0x27, 0xa1, 0x8c];
const VIDEO_RE: &str = r"^https?://(?:www\.)?ivi\.(?:ru|tv)/(?:watch/(?:[^/]+/)?|video/player\?.*?videoId=)(\d+)";
const COMPILATION_RE: &str = r"^https?://(?:www\.)?ivi\.ru/watch/([a-z\d_-]+)(?:/season(\d+))?/?$";
/// Sorted by quality.
const KNOWN_FORMATS: &[&str] = &["MP4-low-mobile", "MP4-mobile", "FLV-lo", "MP4-lo", "FLV-hi", "MP4-hi", "MP4-SHQ", "MP4-HD720", "MP4-HD1080"];

fn compilation(url: &str) -> Option<(String, Option<String>)> {
    let c = crate::extract::util::regex_cached(COMPILATION_RE).ok()?.captures(url)?;
    let id = c.get(1)?.as_str();
    // yt-dlp's `(?!\d+)`: a compilation id never starts with a digit.
    if id.starts_with(|ch: char| ch.is_ascii_digit()) {
        return None;
    }
    Some((id.to_string(), c.get(2).map(|m| m.as_str().to_string())))
}

pub fn matches(url: &str) -> bool {
    cap(VIDEO_RE, url, "").is_some() || compilation(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(id) = cap(VIDEO_RE, url, "") {
        return video(http, url, &id).await;
    }
    let (cid, season) = compilation(url).ok_or_else(|| ExtractError::unsupported(url))?;
    compilation_list(http, &cid, season).await
}

async fn video(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    // Python's json.dumps layout: the signature covers these exact bytes.
    let body = format!(
        r#"{{"method": "da.content.get", "params": ["{id}", {{"site": "s353", "referrer": "http://www.ivi.ru/watch/{id}", "contentid": "{id}"}}]}}"#
    );
    let ts = http
        .post_raw(LIGHT_URL, r#"{"method": "da.timestamp.get", "params": []}"#.into(), &[])
        .await
        .ok()
        .and_then(|v| jstr(&v, &["result"]));
    let api = match &ts {
        Some(ts) => {
            let mut signed = ts.as_bytes().to_vec();
            signed.extend_from_slice(body.as_bytes());
            let sign: String = blowfish_cmac(&LIGHT_KEY, &signed).iter().map(|b| format!("{b:02x}")).collect();
            format!("{LIGHT_URL}?ts={}&sign={sign}", crate::extract::util::enc(ts))
        }
        None => LIGHT_URL.to_string(),
    };
    let v = http.post_raw(&api, body, &[]).await?;
    if let Some(err) = v["error"].as_object() {
        let origin = err.get("origin").and_then(|o| o.as_str()).unwrap_or("");
        let msg = err.get("user_message").or_else(|| err.get("message")).and_then(|m| m.as_str()).unwrap_or("").to_string();
        return Err(match origin {
            "NotAllowedForLocation" => ExtractError::new("GEO_BLOCKED", format!("ivi: this video is only available in Russia ({msg})")),
            "NoRedisValidData" => ExtractError::unavailable(format!("ivi: video {id} does not exist")),
            _ => ExtractError::unavailable(format!("ivi: unable to download video {id}: {msg}")),
        });
    }
    let r = &v["result"];
    let mut drm = false;
    let mut formats = Vec::new();
    for f in r["files"].as_array().into_iter().flatten() {
        let (Some(u), Some(cf)) = (jstr(f, &["url"]), jstr(f, &["content_format"])) else { continue };
        if cf.contains("-MDRM-") || cf.contains("-FPS-") {
            drm = true;
            continue;
        }
        let ext = if cf.starts_with("FLV") { "flv" } else { "mp4" };
        let mut fmt = if u.contains(".m3u8") { Format::hls(&cf, &u) } else { Format::http(&cf, &u, ext) };
        fmt.filesize = ju64(f, &["size_in_bytes"]);
        fmt.preference = KNOWN_FORMATS.iter().position(|k| *k == cf).map(|p| p as i32);
        formats.push(fmt);
    }
    if formats.is_empty() {
        return Err(if drm { ExtractError::drm("ivi") } else { ExtractError::unavailable("ivi gave no video file") });
    }
    let title = jstr(r, &["title"]).unwrap_or_else(|| id.to_string());
    let title = match jstr(r, &["compilation"]) {
        Some(c) => format!("{c} - {title}"),
        None => title,
    };
    let page = http.get_text(url, &[]).await.map(|(_, p)| p).unwrap_or_default();
    let description = meta(&page, &["og:description", "description"]);
    let thumbnails: Vec<Thumbnail> =
        r["preview"].as_array().into_iter().flatten().filter_map(|p| jstr(p, &["url"])).map(|url| Thumbnail { url, ..Default::default() }).collect();
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title,
        extractor: "ivi".into(),
        webpage_url: url.to_string(),
        description,
        duration: crate::extract::util::jnum(r, &["duration"]),
        thumbnail: thumbnails.last().map(|t| t.url.clone()),
        thumbnails,
        formats,
        ..Default::default()
    }))
}

async fn compilation_list(http: &Http, cid: &str, season: Option<String>) -> Result<Extracted> {
    let entries_of = |html: &str| -> Vec<Entry> {
        let re = crate::extract::util::regex_cached(&format!(r#"<a\b[^>]+\bhref=["']/watch/{}/(\d+)["']"#, regex::escape(cid))).expect("re");
        re.captures_iter(html)
            .map(|c| Entry { url: format!("http://www.ivi.ru/watch/{cid}/{}", &c[1]), id: Some(c[1].to_string()), ..Default::default() })
            .collect()
    };
    let (id, page_url) = match &season {
        Some(s) => (format!("{cid}/season{s}"), format!("http://www.ivi.ru/watch/{cid}/season{s}")),
        None => (cid.to_string(), format!("http://www.ivi.ru/watch/{cid}")),
    };
    let (_, page) = http.get_text(&page_url, &[]).await?;
    let title = meta(&page, &["title"]).or_else(|| search_html(&page, &[r"<title>([^<]+)"])).unwrap_or_else(|| id.clone());
    let mut entries = Vec::new();
    let seasons: Vec<String> = if season.is_none() {
        let re = crate::extract::util::regex_cached(&format!(r#"<a href="/watch/{}/season(\d+)"#, regex::escape(cid))).expect("re");
        re.captures_iter(&page).map(|c| c[1].to_string()).collect()
    } else {
        Vec::new()
    };
    if seasons.is_empty() {
        entries = entries_of(&page);
    } else {
        for s in seasons {
            if let Ok((_, p)) = http.get_text(&format!("http://www.ivi.ru/watch/{cid}/season{s}"), &[]).await {
                entries.extend(entries_of(&p));
            }
        }
    }
    if entries.is_empty() {
        // Today's pages render the episode list client-side: ask the mobile API, as the page does.
        if let Some(num) = search(&page, &[r#""compilation"\s*:\s*\{\s*"(\d+)""#]) {
            let app = search(&page, &[r#""appVersion"\s*:\s*\{\s*"info"\s*:\s*\{\s*"id"\s*:\s*(\d+)"#]).unwrap_or_else(|| "870".into());
            let season_q = season.as_deref().map(|s| format!("&season={s}")).unwrap_or_default();
            for from in (0..2000).step_by(100) {
                let api = format!(
                    "https://api.ivi.ru/mobileapi/videofromcompilation/v5/?id={num}&app_version={app}{season_q}&from={from}&to={}",
                    from + 99
                );
                let Ok(v) = http.get_json(&api, &[]).await else { break };
                let list = v["result"].as_array().cloned().unwrap_or_default();
                entries.extend(list.iter().filter_map(|e| {
                    let vid = jstr(e, &["id"])?;
                    Some(Entry { url: format!("http://www.ivi.ru/watch/{cid}/{vid}"), id: Some(vid), title: jstr(e, &["title"]), ..Default::default() })
                }));
                if list.len() < 100 {
                    break;
                }
            }
            if entries.is_empty() {
                return Err(ExtractError::new("GEO_BLOCKED", "ivi: this series lists no episodes outside Russia"));
            }
        }
    }
    let mut seen = std::collections::HashSet::new();
    entries.retain(|e| seen.insert(e.url.clone()));
    Ok(Extracted::Playlist(Playlist { id, title, extractor: "ivi:compilation".into(), webpage_url: page_url, entries, ..Default::default() }))
}

// --- Blowfish and CMAC (the player's request signature) ---

/// The fractional hexadecimal digits of pi as 1042 big-endian words: Blowfish's initial P-array (18) and S-boxes
/// (4 × 256), computed once with Machin's formula in fixed point instead of a 4 KB constant table.
fn pi_words() -> &'static [u32] {
    static PI: OnceLock<Vec<u32>> = OnceLock::new();
    PI.get_or_init(|| {
        const WORDS: usize = 18 + 4 * 256;
        const FRAC: usize = WORDS + 3; // guard words against truncation error
        let len = FRAC + 1; // plus the integer part
        // Little-endian limbs of x * 2^(32*FRAC).
        fn div_small(a: &mut [u32], d: u32) {
            let mut rem: u64 = 0;
            for limb in a.iter_mut().rev() {
                let cur = (rem << 32) | *limb as u64;
                *limb = (cur / d as u64) as u32;
                rem = cur % d as u64;
            }
        }
        fn add(a: &mut [u32], b: &[u32]) {
            let mut carry = 0u64;
            for (x, y) in a.iter_mut().zip(b) {
                let s = *x as u64 + *y as u64 + carry;
                *x = s as u32;
                carry = s >> 32;
            }
        }
        fn sub(a: &mut [u32], b: &[u32]) {
            let mut borrow = 0i64;
            for (x, y) in a.iter_mut().zip(b) {
                let s = *x as i64 - *y as i64 - borrow;
                *x = s as u32;
                borrow = if s < 0 { 1 } else { 0 };
            }
        }
        // `mult` * arctan(1/x), added to `acc` (or subtracted when `minus`).
        let arctan = |acc: &mut Vec<u32>, x: u32, mult: u32, minus: bool| {
            let mut term = vec![0u32; len];
            term[FRAC] = mult;
            div_small(&mut term, x);
            let x2 = x * x;
            let mut k: u32 = 0;
            let mut t = vec![0u32; len];
            loop {
                if term.iter().all(|&l| l == 0) {
                    break;
                }
                t.copy_from_slice(&term);
                div_small(&mut t, 2 * k + 1);
                if (k % 2 == 0) != minus {
                    add(acc, &t);
                } else {
                    sub(acc, &t);
                }
                div_small(&mut term, x2);
                k += 1;
            }
        };
        let mut pi = vec![0u32; len];
        arctan(&mut pi, 5, 16, false);
        arctan(&mut pi, 239, 4, true);
        (0..WORDS).map(|i| pi[FRAC - 1 - i]).collect()
    })
}

struct Blowfish {
    p: [u32; 18],
    s: [[u32; 256]; 4],
}

impl Blowfish {
    fn new(key: &[u8]) -> Self {
        let pi = pi_words();
        let mut bf = Blowfish { p: [0; 18], s: [[0; 256]; 4] };
        bf.p.copy_from_slice(&pi[..18]);
        for (i, sbox) in bf.s.iter_mut().enumerate() {
            sbox.copy_from_slice(&pi[18 + i * 256..18 + (i + 1) * 256]);
        }
        let mut j = 0;
        for p in bf.p.iter_mut() {
            let mut w = 0u32;
            for _ in 0..4 {
                w = (w << 8) | key[j % key.len()] as u32;
                j += 1;
            }
            *p ^= w;
        }
        let (mut l, mut r) = (0u32, 0u32);
        for i in (0..18).step_by(2) {
            (l, r) = bf.encrypt_words(l, r);
            bf.p[i] = l;
            bf.p[i + 1] = r;
        }
        for s in 0..4 {
            for i in (0..256).step_by(2) {
                (l, r) = bf.encrypt_words(l, r);
                bf.s[s][i] = l;
                bf.s[s][i + 1] = r;
            }
        }
        bf
    }

    fn f(&self, x: u32) -> u32 {
        let [a, b, c, d] = x.to_be_bytes();
        (self.s[0][a as usize].wrapping_add(self.s[1][b as usize]) ^ self.s[2][c as usize]).wrapping_add(self.s[3][d as usize])
    }

    fn encrypt_words(&self, mut l: u32, mut r: u32) -> (u32, u32) {
        for i in 0..16 {
            l ^= self.p[i];
            r ^= self.f(l);
            std::mem::swap(&mut l, &mut r);
        }
        std::mem::swap(&mut l, &mut r);
        r ^= self.p[16];
        l ^= self.p[17];
        (l, r)
    }

    fn encrypt(&self, block: [u8; 8]) -> [u8; 8] {
        let l = u32::from_be_bytes([block[0], block[1], block[2], block[3]]);
        let r = u32::from_be_bytes([block[4], block[5], block[6], block[7]]);
        let (l, r) = self.encrypt_words(l, r);
        let mut out = [0u8; 8];
        out[..4].copy_from_slice(&l.to_be_bytes());
        out[4..].copy_from_slice(&r.to_be_bytes());
        out
    }
}

/// CMAC (RFC 4493, with the 64-bit block constant 0x1B) over Blowfish keyed with `key`.
fn blowfish_cmac(key: &[u8], msg: &[u8]) -> [u8; 8] {
    let bf = Blowfish::new(key);
    let dbl = |b: [u8; 8]| -> [u8; 8] {
        let v = u64::from_be_bytes(b);
        let mut d = v << 1;
        if v >> 63 == 1 {
            d ^= 0x1B;
        }
        d.to_be_bytes()
    };
    let k1 = dbl(bf.encrypt([0; 8]));
    let k2 = dbl(k1);
    let n = msg.len().div_ceil(8).max(1);
    let complete = !msg.is_empty() && msg.len() % 8 == 0;
    let mut x = [0u8; 8];
    for i in 0..n {
        let mut block = [0u8; 8];
        let chunk = &msg[(i * 8).min(msg.len())..((i + 1) * 8).min(msg.len())];
        block[..chunk.len()].copy_from_slice(chunk);
        if i == n - 1 {
            if complete {
                block.iter_mut().zip(k1).for_each(|(b, k)| *b ^= k);
            } else {
                block[chunk.len()] = 0x80;
                block.iter_mut().zip(k2).for_each(|(b, k)| *b ^= k);
            }
        }
        x.iter_mut().zip(block).for_each(|(a, b)| *a ^= b);
        x = bf.encrypt(x);
    }
    x
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    #[test]
    fn pi_tables() {
        let p = pi_words();
        assert_eq!(p[0], 0x243F6A88);
        assert_eq!(p[17], 0x8979FB1B);
        assert_eq!(p[18], 0xD1310BA6); // S0[0]
        assert_eq!(p[18 + 1023], 0x3AC372E6); // S3[255]
    }

    #[test]
    fn blowfish_vectors() {
        // Eric Young's test vectors.
        assert_eq!(hex(&Blowfish::new(&[0; 8]).encrypt([0; 8])), "4ef997456198dd78");
        assert_eq!(hex(&Blowfish::new(&[0xff; 8]).encrypt([0xff; 8])), "51866fd5b85ecb8a");
        let key = [0x01, 0x23, 0x45, 0x67, 0x89, 0xAB, 0xCD, 0xEF];
        assert_eq!(hex(&Blowfish::new(&key).encrypt([0x11; 8])), "61f9c3802281b096");
    }

    #[test]
    fn cmac_shapes() {
        // Deterministic, 8 bytes, and sensitive to every byte.
        let a = blowfish_cmac(&LIGHT_KEY, b"kCleWCvrP08{}");
        assert_eq!(a, blowfish_cmac(&LIGHT_KEY, b"kCleWCvrP08{}"));
        assert_ne!(a, blowfish_cmac(&LIGHT_KEY, b"kCleWCvrP08{ }"));
        assert_ne!(blowfish_cmac(&LIGHT_KEY, b""), blowfish_cmac(&LIGHT_KEY, b"12345678"));
    }

    #[test]
    fn urls() {
        assert_eq!(cap(VIDEO_RE, "http://www.ivi.ru/watch/53141", "").as_deref(), Some("53141"));
        assert_eq!(cap(VIDEO_RE, "http://www.ivi.ru/watch/dvoe_iz_lartsa/9549", "").as_deref(), Some("9549"));
        assert_eq!(cap(VIDEO_RE, "https://www.ivi.tv/watch/33560/", "").as_deref(), Some("33560"));
        assert_eq!(compilation("http://www.ivi.ru/watch/dvoe_iz_lartsa"), Some(("dvoe_iz_lartsa".into(), None)));
        assert_eq!(compilation("http://www.ivi.ru/watch/dvoe_iz_lartsa/season1"), Some(("dvoe_iz_lartsa".into(), Some("1".into()))));
        assert_eq!(compilation("http://www.ivi.ru/watch/53141"), None);
    }
}
