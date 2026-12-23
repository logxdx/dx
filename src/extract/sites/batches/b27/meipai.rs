//! Meipai 美拍 (`meipai.com/media/<id>`): a replayed live stream's HLS link (`file: encodeURIComponent("...")`), else the
//! uploaded video's `data-video` link, which the web player obfuscates (`decodeMp4.decode`, undone here). Meipai has
//! wound down; most media pages now show the home page.

use super::common::cap;
use crate::extract::util::{base64_decode, meta, parse_duration, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

fn media_id(url: &str) -> Option<String> {
    cap(r"^https?://(?:www\.)?meipai\.com/media/(\d+)", url, "")
}

pub fn matches(url: &str) -> bool {
    media_id(url).is_some()
}

/// The web player's `decodeMp4.decode`: a hex prefix says where two junk runs were spliced into a base64 link.
fn decode_mp4(s: &str) -> Option<String> {
    if !s.is_ascii() || s.len() < 4 {
        return None;
    }
    let hex: String = s[..4].chars().rev().collect();
    let body = &s[4..];
    let dec = u64::from_str_radix(&hex, 16).ok()?.to_string();
    let digits: Vec<usize> = dec.chars().filter_map(|c| c.to_digit(10).map(|d| d as usize)).collect();
    if digits.len() < 4 {
        return None;
    }
    let (pre, tail) = (&digits[..2], &digits[2..]);
    // `substr(a, [p, n])`: a[..p] + a[p..] with its first occurrence of a[p..p+n] removed.
    let cut = |a: &str, p: usize, n: usize| -> Option<String> {
        let p = p.min(a.len());
        let d = &a[p..(p + n).min(a.len())];
        Some(format!("{}{}", &a[..p], a[p..].replacen(d, "", 1)))
    };
    let d = cut(body, pre[0], pre[1])?;
    let p = d.len().checked_sub(tail[0] + tail[1])?;
    let enc = cut(&d, p, tail[1])?;
    String::from_utf8(base64_decode(&enc)?).ok()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = media_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(url, &[]).await?;
    let mut formats = Vec::new();
    if let Some(m3u8) = cap(r#"file:\s*encodeURIComponent\(["']([^"']+)["']\)"#, &html, "") {
        formats.push(Format::hls("hls", &m3u8));
    }
    if formats.is_empty() {
        if let Some(v) = cap(r#"data-video=["']([^"']+)["']"#, &html, "") {
            let link = if v.starts_with("http") || v.starts_with("//") { Some(v) } else { decode_mp4(&v) };
            if let Some(l) = link {
                formats.push(Format::http("http", &crate::extract::util::abs_url(&l), "mp4"));
            }
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Meipai: this video was removed or no longer exists"));
    }
    let title = crate::extract::util::html_title(&html).unwrap_or_else(|| id.clone());
    let ts = meta(&html, &["og:video:release_date"]).and_then(|d| unix_from_iso(&d));
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title,
        extractor: "Meipai".into(),
        webpage_url: url.to_string(),
        description: meta(&html, &["og:description", "description"]),
        thumbnail: meta(&html, &["og:image"]),
        duration: meta(&html, &["duration"]).and_then(|d| parse_duration(&d)),
        view_count: meta(&html, &["interactionCount"]).and_then(|v| v.parse().ok()),
        uploader: meta(&html, &["og:video:director"]),
        tags: meta(&html, &["og:video:tag"]).map(|t| t.split(',').map(str::trim).filter(|x| !x.is_empty()).map(str::to_string).collect()).unwrap_or_default(),
        timestamp: ts,
        upload_date: ts.map(crate::extract::util::date_from_unix),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The inverse of `decode_mp4` for a given hex prefix and junk, as the site builds it.
    fn encode(plain: &str, hex4: &str, j1: &str, j2: &str) -> String {
        let b64 = crate::extract::ws::b64(plain.as_bytes());
        let dec = u64::from_str_radix(&hex4.chars().rev().collect::<String>(), 16).unwrap().to_string();
        let d: Vec<usize> = dec.chars().map(|c| c.to_digit(10).unwrap() as usize).collect();
        // Insert j2 (length d[3]) so that it sits d[2] chars before the end, then j1 (length d[1]) at d[0].
        assert_eq!(j1.len(), d[1]);
        assert_eq!(j2.len(), d[3]);
        let at = b64.len() - d[2];
        let s = format!("{}{}{}", &b64[..at], j2, &b64[at..]);
        let s = format!("{}{}{}", &s[..d[0]], j1, &s[d[0]..]);
        format!("{hex4}{s}")
    }

    #[test]
    fn decode() {
        assert_eq!(media_id("http://www.meipai.com/media/531697625").as_deref(), Some("531697625"));
        // 0x1A2B reversed in the prefix: "B2A1" -> 6699 -> pre [6, 6], tail [9, 9].
        let plain = "https://mvvideo1.meitudata.com/abc/def.mp4";
        let enc = encode(plain, "B2A1", "zzzzzz", "yyyyyyyyy");
        assert_eq!(decode_mp4(&enc).as_deref(), Some(plain));
    }
}
