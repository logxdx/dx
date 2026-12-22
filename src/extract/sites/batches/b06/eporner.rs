//! EPORNER (`eporner.com/video-<id>/<slug>`, `/hd-porn/<id>/<slug>`, `/embed/<id>`), as yt-dlp's Eporner
//! extractor: the page's player hash, re-encoded the way the site's player does (each 8 hex digits in base 36),
//! opens the `xhr/video/<id>` API that lists the MP4 (and AV1) and HLS files.

use super::common::{fetch, height_of, ld_video, media, merge_ld, rx, search, str_to_int, unescape};
use crate::extract::util::{enc, meta, parse_duration};
use crate::extract::{ExtractError, Extracted, Format, Http, Result};

fn ids(url: &str) -> Option<(String, Option<String>)> {
    let c = rx(r"^https?://(?:www\.)?eporner\.com/(?:(?:hd-porn|embed)/|video-)(\w+)(?:/([\w-]+))?").captures(url)?;
    Some((c[1].to_string(), c.get(2).map(|m| m.as_str().to_string())))
}

pub fn matches(url: &str) -> bool {
    ids(url).is_some()
}

fn base36(mut n: u64) -> String {
    const T: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if n == 0 {
        return "0".into();
    }
    let mut out = Vec::new();
    while n > 0 {
        out.push(T[(n % 36) as usize]);
        n /= 36;
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

/// The player's hash as the API wants it (reverse engineered from vjs.js, per yt-dlp).
fn calc_hash(h: &str) -> Option<String> {
    (0..32).step_by(8).map(|i| h.get(i..i + 8).and_then(|p| u64::from_str_radix(p, 16).ok()).map(base36)).collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    ids(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let page_url = url.replacen("http://", "https://", 1);
    let (final_url, page) = fetch(http, "EPORNER", &page_url, &[]).await?;
    // The site redirects old numeric ids to the current ones.
    let (id, _) = ids(&final_url).or_else(|| ids(url)).ok_or_else(|| ExtractError::unsupported(url))?;
    let hash = search(&page, &[r#"hash\s*[:=]\s*["']([\da-f]{32})"#]).ok_or_else(|| ExtractError::parse("EPORNER: no player hash"))?;
    let title = meta(&page, &["og:title"])
        .or_else(|| search(&page, &[r"<title>(.+?) - EPORNER"]))
        .map(|t| unescape(&t))
        .ok_or_else(|| ExtractError::parse("EPORNER: no title"))?;
    let api = format!(
        "https://www.eporner.com/xhr/video/{id}?hash={}&device=generic&domain=www.eporner.com&fallback=false",
        enc(&calc_hash(&hash).unwrap_or_default())
    );
    let video = http.get_json(&api, &[("Referer", &final_url)]).await?;
    if video["available"] == false {
        return Err(ExtractError::unavailable(format!("EPORNER said: {}", video["message"].as_str().unwrap_or("not available"))));
    }
    let has_av1 = page.contains("download-av1");
    let mut formats = Vec::new();
    for (kind, list) in video["sources"].as_object().into_iter().flatten() {
        for (fid, f) in list.as_object().into_iter().flatten() {
            let Some(src) = f["src"].as_str().filter(|s| s.starts_with("http")) else { continue };
            if kind == "hls" {
                formats.push(Format::hls(&format!("hls-{fid}"), src));
                continue;
            }
            let height = height_of(fid);
            let fps = search(fid, &[r"(\d+)fps"]).and_then(|f| f.parse::<f64>().ok());
            let mut fm = Format::http(fid, src, "mp4");
            fm.height = height;
            fm.fps = fps;
            formats.push(fm);
            if has_av1 {
                let mut a = Format::http(&format!("av1-{fid}"), &src.replace(".mp4", "-av1.mp4"), "mp4");
                a.height = height;
                a.fps = fps;
                a.vcodec = Some("av1".into());
                formats.push(a);
            }
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("EPORNER: the video has no files"));
    }
    let mut m = media("eporner", &id, &title.trim_end_matches(" - EPORNER").to_string(), &final_url);
    m.duration = meta(&page, &["duration"]).and_then(|d| parse_duration(&d));
    m.view_count = search(&page, &[r#"id=["']cinemaviews1["'][^>]*>\s*([0-9,]+)"#]).and_then(|v| str_to_int(&v));
    if let Some(ld) = ld_video(&page) {
        merge_ld(&mut m, &ld);
    }
    m.formats = formats;
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_hash() {
        assert_eq!(ids("http://www.eporner.com/hd-porn/95008/Infamous-Tiffany-Teen-Strip-Tease-Video/").unwrap().0, "95008");
        assert_eq!(ids("http://www.eporner.com/hd-porn/3YRUtzMcWn0").unwrap().0, "3YRUtzMcWn0");
        assert_eq!(ids("http://www.eporner.com/embed/3YRUtzMcWn0").unwrap().0, "3YRUtzMcWn0");
        assert_eq!(ids("https://www.eporner.com/video-FJsA19J3Y3H/one-of-the-greats/").unwrap(), ("FJsA19J3Y3H".into(), Some("one-of-the-greats".into())));
        assert!(!matches("https://www.eporner.com/cat/hd-1080p/"));
        // Checked against yt-dlp's calc_hash.
        assert_eq!(base36(188802684), "34ep30");
        assert_eq!(calc_hash("0b40e67cf50b8118a800ab9e36142783").unwrap(), "34ep301vzooig1am4q72f06dtv");
        assert_eq!(base36(0), "0");
    }
}
