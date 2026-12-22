//! VK videos and clips (`vk.com/video-1_2`, `vkvideo.ru/video-1_2`, `vk.com/clip-1_2`, `?z=video-1_2` links,
//! `video_ext.php?oid=&id=` embeds), read from the `al_video.php` answer the site's own player loads: progressive MP4
//! per height, the HLS and DASH manifests, subtitles. A video VK only links to another host (YouTube, Rutube, ...)
//! is handed to that host's extractor.

use crate::extract::util::{date_from_unix, host, html_unescape, jnum, jstr, query_param};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

fn vk_host(url: &str) -> bool {
    let h = host(url);
    matches!(h.as_str(), "vk.com" | "new.vk.com" | "vk.ru" | "vkvideo.ru") || h.ends_with(".vkvideo.ru")
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// `<owner>_<id>` (owner negative for a community).
fn video_id(url: &str) -> Option<String> {
    if !vk_host(url) {
        return None;
    }
    let u = url::Url::parse(url).ok()?;
    if u.path().trim_end_matches('/') == "/video_ext.php" {
        let (oid, id) = (query_param(url, "oid")?, query_param(url, "id")?);
        let ok = oid.trim_start_matches('-').chars().all(|c| c.is_ascii_digit()) && id.chars().all(|c| c.is_ascii_digit());
        return (ok && !id.is_empty() && oid != "-" && !oid.is_empty()).then(|| format!("{oid}_{id}"));
    }
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^(?:video|clip)(-?\d+_\d+)$").unwrap());
    let first = u.path().trim_matches('/');
    if let Some(c) = re.captures(first) {
        return Some(c[1].to_string());
    }
    // `vk.com/videos-77521?z=video-77521_162222515%2Fclub77521`, `vk.com/feed?z=video...`
    let z = query_param(url, "z")?;
    let z = z.split('/').next().unwrap_or("");
    re.captures(z).map(|c| c[1].to_string())
}

/// Windows-1251, which `al_video.php` answers in.
fn decode_cp1251(b: &[u8]) -> String {
    const HIGH: [char; 64] = [
        'Ђ', 'Ѓ', '‚', 'ѓ', '„', '…', '†', '‡', '€', '‰', 'Љ', '‹', 'Њ', 'Ќ', 'Ћ', 'Џ', 'ђ', '‘', '’', '“', '”', '•', '–', '—',
        '\u{fffd}', '™', 'љ', '›', 'њ', 'ќ', 'ћ', 'џ', '\u{a0}', 'Ў', 'ў', 'Ј', '¤', 'Ґ', '¦', '§', 'Ё', '©', 'Є', '«', '¬',
        '\u{ad}', '®', 'Ї', '°', '±', 'І', 'і', 'ґ', 'µ', '¶', '·', 'ё', '№', 'є', '»', 'ј', 'Ѕ', 'ѕ', 'ї',
    ];
    b.iter()
        .map(|&c| match c {
            0..=0x7f => c as char,
            0x80..=0xbf => HIGH[(c - 0x80) as usize],
            _ => char::from_u32(0x410 + (c - 0xc0) as u32).unwrap_or('\u{fffd}'),
        })
        .collect()
}

fn height_of(key: &str) -> Option<u32> {
    let digits: String = key.trim_start_matches("url").trim_start_matches("cache").chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// The formats in the player's parameters (`url720`, `hls`, `dash_sep`, ...).
fn formats_from(params: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    let Some(m) = params.as_object() else { return out };
    for (k, v) in m {
        let Some(u) = v.as_str().filter(|u| u.starts_with("http") || u.starts_with("//")) else { continue };
        let u = crate::extract::util::abs_url(u);
        if k.starts_with("url") || k.starts_with("cache") || matches!(k.as_str(), "extra_data" | "live_mp4" | "postlive_mp4") {
            if k.starts_with("url") || k.starts_with("cache") {
                if height_of(k).is_none() {
                    continue;
                }
            }
            let mut f = Format::http(k, &u, "mp4");
            f.height = height_of(k);
            out.push(f);
        } else if k.starts_with("hls") && k != "hls_live_playback" {
            out.push(Format::hls(k, &u));
        } else if k.starts_with("dash") && !matches!(k.as_str(), "dash_live_playback" | "dash_uni") {
            out.push(Format::dash(k, &u));
        }
    }
    out
}

fn subtitles_from(params: &Value) -> BTreeMap<String, Vec<Subtitle>> {
    let mut subs: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for s in params["subs"].as_array().into_iter().flatten() {
        let Some(u) = jstr(s, &["url"]) else { continue };
        let ext = jstr(s, &["title"]).and_then(|t| t.rsplit('.').next().map(str::to_string)).filter(|e| e.len() <= 4).unwrap_or_else(|| "vtt".into());
        subs.entry(jstr(s, &["lang"]).unwrap_or_else(|| "en".into())).or_default().push(Subtitle { url: u, ext, name: None });
    }
    subs
}

/// Plain text of a bit of VK's HTML (an error message).
fn clean(s: &str) -> String {
    static TAG: OnceLock<Regex> = OnceLock::new();
    let t = TAG.get_or_init(|| Regex::new(r"(?s)<[^>]*>").unwrap()).replace_all(s, " ");
    html_unescape(t.split_whitespace().collect::<Vec<_>>().join(" ").as_str())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let mut form = vec![("act", "show".to_string()), ("video", id.clone()), ("al", "1".to_string())];
    // Some videos only play with the playlist they were linked from.
    if let Some(list) = query_param(url, "list").filter(|l| l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')) {
        form.push(("list", list));
    }
    let form: Vec<(&str, &str)> = form.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let endpoint = "https://vk.com/al_video.php";
    let (final_url, body) = http
        .post_form_bytes(endpoint, &form, &[("Referer", endpoint), ("X-Requested-With", "XMLHttpRequest")])
        .await?;
    if url::Url::parse(&final_url).is_ok_and(|u| u.path() == "/challenge.html") {
        return Err(ExtractError::blocked("vk.com"));
    }
    let text = decode_cp1251(&body);
    let d: Value = serde_json::from_str(&text).map_err(|e| ExtractError::parse(format!("VK: not JSON ({e})")))?;
    let payload = d["payload"].as_array().ok_or_else(|| ExtractError::parse("VK: no payload"))?;
    let code = payload.first().map(|c| c.as_str().map(str::to_string).unwrap_or_else(|| c.to_string())).unwrap_or_default();
    let items = payload.get(1).and_then(Value::as_array).cloned().unwrap_or_default();
    match code.as_str() {
        "3" => return Err(ExtractError::login("VK: this video needs a signed-in session (--cookies)")),
        "8" => {
            let msg = items.first().and_then(Value::as_str).map(clean).unwrap_or_default();
            return Err(ExtractError::unavailable(format!("VK: {}", msg.trim_matches('"'))));
        }
        _ => {}
    }
    let info_page = items.get(1).and_then(Value::as_str).unwrap_or("");
    let opts = items.last().cloned().unwrap_or(Value::Null);
    let mv = &opts["mvData"];
    let params = opts.pointer("/player/params/0").cloned().unwrap_or(Value::Null);
    let formats = formats_from(&params);
    if formats.is_empty() {
        // A video VK hosts elsewhere: the page has that host's player.
        let page = format!("https://vk.com/video{id}");
        if let Some(embed) = super::generic::find_embeds(&page, info_page).into_iter().next() {
            return Ok(Extracted::Url { url: embed });
        }
        let msg = clean(info_page);
        return Err(if msg.is_empty() {
            ExtractError::unavailable("VK returned no streams (private, removed or needs --cookies)")
        } else {
            ExtractError::unavailable(format!("VK: {}", msg.chars().take(200).collect::<String>()))
        });
    }
    let ts = jnum(&params, &["date"]).map(|t| t as i64).filter(|t| *t > 0);
    let title = jstr(mv, &["title"]).or_else(|| jstr(&params, &["md_title"])).map(|t| html_unescape(&t)).unwrap_or_else(|| id.clone());
    let description = jstr(mv, &["desc"]).map(|d| clean(&d.replace("<br>", "\n"))).filter(|d| !d.is_empty());
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title,
        extractor: "vk".into(),
        webpage_url: format!("https://vkvideo.ru/video{id}"),
        description,
        uploader: jstr(&params, &["md_author"]).map(|a| html_unescape(&a)),
        uploader_id: jstr(&params, &["author_id"]).or_else(|| jstr(mv, &["authorId"])),
        duration: jnum(mv, &["duration"]).or_else(|| jnum(&params, &["duration"])),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        like_count: jnum(mv, &["likes"]).map(|x| x as u64),
        thumbnail: jstr(&params, &["jpg"]),
        is_live: Some(jnum(&params, &["live"]) == Some(2.0)),
        subtitles: subtitles_from(&params),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids() {
        assert_eq!(video_id("https://vk.com/video205387401_165548505").as_deref(), Some("205387401_165548505"));
        assert_eq!(video_id("https://vkvideo.ru/video-18403220_456239696").as_deref(), Some("-18403220_456239696"));
        assert_eq!(video_id("https://vk.com/clip30014565_456240946").as_deref(), Some("30014565_456240946"));
        assert_eq!(video_id("https://vk.com/videos-77521?z=video-77521_162222515%2Fclub77521").as_deref(), Some("-77521_162222515"));
        assert_eq!(video_id("https://vk.com/video_ext.php?oid=-77521&id=162222515&hash=87b046504ccd8bfa").as_deref(), Some("-77521_162222515"));
        assert_eq!(video_id("https://m.vk.com/video-93049196_456239755?list=ln-cBjJ7S4jYYx3ADnmDT").as_deref(), Some("-93049196_456239755"));
        assert_eq!(video_id("https://vksport.vkvideo.ru/video-124096712_456240773").as_deref(), Some("-124096712_456240773"));
        assert_eq!(video_id("https://vk.com/video/@mobidevices"), None);
        assert_eq!(video_id("https://vk.com/wall-23538238_35"), None);
        assert_eq!(video_id("https://example.com/video1_2"), None);
    }

    #[test]
    fn cp1251_and_params() {
        assert_eq!(decode_cp1251(&[0xcf, 0xf0, 0xe8, 0xe2, 0xe5, 0xf2, b'!', 0xa8]), "Привет!Ё");
        let p = serde_json::json!({"url240": "https://a/240", "url720": "https://a/720", "hls": "https://a/m.m3u8",
            "hls_live_playback": "https://a/l.m3u8", "dash_sep": "https://a/d.mpd", "dash_uni": "https://a/u.mpd", "jpg": "https://a/t.jpg",
            "subs": [{"lang": "ru", "url": "https://a/s.vtt", "title": "ru.vtt"}]});
        let mut ids: Vec<String> = formats_from(&p).into_iter().map(|f| format!("{}:{:?}", f.format_id, f.height)).collect();
        ids.sort();
        assert_eq!(ids, vec!["dash_sep:None", "hls:None", "url240:Some(240)", "url720:Some(720)"]);
        assert_eq!(subtitles_from(&p)["ru"][0].ext, "vtt");
    }
}
