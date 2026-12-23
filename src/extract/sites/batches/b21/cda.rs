//! CDA (cda.pl), the Polish video host: a video (`cda.pl/video/<id>`, `m.cda.pl/video/<id>`,
//! `ebd.cda.pl/<w>x<h>/<id>`) from its web player, and a user's folder (`cda.pl/<user>/folder/<id>`) as a playlist.
//! The player hides each file link behind a simple character rotation, undone here as yt-dlp does. Premium films
//! answer LOGIN_REQUIRED; a page behind Cloudflare's check answers BLOCKED.

use super::common::search;
use crate::extract::util::{html_unescape, json_ld, jstr, meta, parse_duration, url_join};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::{json, Value};

const BASE: &str = "https://www.cda.pl";

#[derive(Debug, PartialEq)]
enum Kind {
    Video(String),
    Folder(String, String),
}

fn kind(url: &str) -> Option<Kind> {
    let v = crate::extract::util::regex_cached(r"^https?://(?:(?:(?:www|m)\.)?cda\.pl/video|ebd\.cda\.pl/[0-9]+x[0-9]+)/([0-9a-z]+)").ok()?;
    if let Some(c) = v.captures(url) {
        return Some(Kind::Video(c[1].to_string()));
    }
    let f = crate::extract::util::regex_cached(r"^https?://(?:(?:www|m)\.)?cda\.pl/([\w-]+)/folder/(\d+)").ok()?;
    let c = f.captures(url)?;
    Some(Kind::Folder(c[1].to_string(), c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// rot13 of ASCII letters.
fn rot13(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            'a'..='z' => (((c as u8 - b'a') + 13) % 26 + b'a') as char,
            'A'..='Z' => (((c as u8 - b'A') + 13) % 26 + b'A') as char,
            c => c,
        })
        .collect()
}

/// The player's obfuscated `file` as a link (player.js `decrypt_file`).
fn decrypt_file(a: &str) -> String {
    let mut a = a.to_string();
    for p in ["_XDDD", "_CDA", "_ADC", "_CXD", "_QWE", "_Q5", "_IKSDE"] {
        a = a.replace(p, "");
    }
    let a = url::form_urlencoded::parse(format!("x={}", a.replace('+', "%2B")).as_bytes())
        .next()
        .map(|(_, v)| v.into_owned())
        .unwrap_or(a);
    let mut a: String = a
        .chars()
        .map(|c| {
            let f = c as u32;
            if (33..=126).contains(&f) {
                char::from_u32(33 + (f + 14) % 94).unwrap_or(c)
            } else {
                c
            }
        })
        .collect();
    a = a.replace(".cda.mp4", "");
    for p in [".2cda.pl", ".3cda.pl"] {
        a = a.replace(p, ".cda.pl");
    }
    if a.contains("/upstream") {
        return format!("https://{}", a.replace("/upstream", ".mp4/upstream"));
    }
    format!("https://{a}.mp4")
}

/// The file link of a player `video` object.
fn file_link(file: &str) -> String {
    if file.starts_with("uggc") {
        let f = rot13(file);
        if f.ends_with("adc.mp4") {
            return f.replace("adc.mp4", ".mp4");
        }
        f
    } else if !file.starts_with("http") {
        decrypt_file(file)
    } else {
        file.to_string()
    }
}

fn player_data(page: &str) -> Option<Value> {
    let raw = search(page, &[r#"player_data='([^']+)'"#, r#"player_data="([^"]+)""#, r#"player_data=\\"(.+?)\\""#])?;
    serde_json::from_str(&html_unescape(&raw)).ok()
}

fn height(q: &str) -> Option<u32> {
    q.strip_suffix('p').and_then(|h| h.parse().ok())
}

async fn page_with_cookie(http: &Http, url: &str, form: Option<&str>) -> Result<(String, String)> {
    let mut headers: Vec<(&str, String)> = vec![("Referer", url.to_string())];
    let mut cookie = "cda.player=html5".to_string();
    if let Some(c) = http.cookie_header(url) {
        cookie = format!("{c}; {cookie}");
    }
    headers.push(("Cookie", cookie));
    let h: Vec<(&str, &str)> = headers.iter().map(|(k, v)| (*k, v.as_str())).collect();
    match form {
        None => http.get_text(url, &h).await,
        Some(field) => {
            let body = http.post_form(url, &[(field, "")], &h).await?;
            Ok((url.to_string(), body))
        }
    }
}

async fn formats_of(http: &Http, page: &str, id: &str, formats: &mut Vec<Format>, duration: &mut Option<f64>) {
    let Some(pd) = player_data(page) else { return };
    let video = &pd["video"];
    let Some(file) = jstr(video, &["file"]) else { return };
    let quals: Vec<(String, String)> = video["qualities"]
        .as_object()
        .map(|o| o.iter().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect())
        .unwrap_or_default();
    let cur = jstr(video, &["quality"]).unwrap_or_default();
    let cur = quals.iter().find(|(_, v)| *v == cur).map(|(k, _)| k.clone()).unwrap_or(cur);
    if !formats.iter().any(|f| f.format_id == cur) {
        let mut f = Format::http(&cur, &file_link(&file), "mp4");
        f.height = height(&cur);
        formats.push(f);
    }
    for (q, cq) in &quals {
        if *q == cur || formats.iter().any(|f| f.format_id == *q) {
            continue;
        }
        let body = json!({"jsonrpc": "2.0", "method": "videoGetLink", "id": 2,
            "params": [id, cq, video["ts"], video["hash2"], {}]});
        let Ok(r) = http.post_json(&format!("{BASE}/video/{id}"), &body, &[("X-Requested-With", "XMLHttpRequest")]).await else { continue };
        if jstr(&r, &["result", "status"]).as_deref() != Some("ok") {
            continue;
        }
        let Some(u) = jstr(&r, &["result", "resp"]).filter(|u| u.starts_with("http")) else { continue };
        if u.contains(".mpd") {
            formats.push(Format::dash("dash", &u));
        } else if u.contains(".m3u8") {
            formats.push(Format::hls("hls", &u));
        } else {
            let mut f = Format::http(q, &u, "mp4");
            f.height = height(q);
            formats.push(f);
        }
    }
    if duration.is_none() {
        *duration = jstr(video, &["duration"]).and_then(|d| parse_duration(&d));
    }
}

async fn video(http: &Http, id: &str, url: &str) -> Result<Extracted> {
    let page_url = format!("{BASE}/video/{id}/vfilm");
    let (final_url, mut page) = page_with_cookie(http, &page_url, None).await?;
    if page.contains("Ten film jest dostępny dla użytkowników premium") {
        return Err(ExtractError::login("CDA: this film is for CDA Premium users (use --cookies from a premium account)"));
    }
    if crate::extract::util::regex_cached(r"niedostępn[ey] w(?:&nbsp;|\s+)Twoim kraju\s*<").map(|r| r.is_match(&page)).unwrap_or(false) {
        return Err(ExtractError::new("GEO_BLOCKED", "CDA: this video is not available in your country (try --proxy)"));
    }
    let mut adult = false;
    if crate::extract::util::regex_cached(r#"<button[^>]+name="[^"]*age_confirm[^"]*""#).map(|r| r.is_match(&page)).unwrap_or(false) {
        page = page_with_cookie(http, &final_url, Some("age_confirm")).await?.1;
        adult = true;
    }
    let mut formats = Vec::new();
    let mut duration = None;
    formats_of(http, &page, id, &mut formats, &mut duration).await;
    let btn = crate::extract::util::regex_cached(r#"<a[^>]+data-quality="[^"]+"[^>]+href="([^"]+)"[^>]+class="quality-btn"[^>]*>([0-9]+p)"#).ok();
    let links: Vec<(String, String)> = btn.map(|r| r.captures_iter(&page).map(|c| (c[1].to_string(), c[2].to_string())).collect()).unwrap_or_default();
    for (href, res) in links {
        if formats.iter().any(|f| f.format_id == res) {
            continue;
        }
        let u = url_join(BASE, &html_unescape(&href));
        let form = adult.then_some("age_confirm");
        if let Ok((_, p)) = page_with_cookie(http, &u, form).await {
            formats_of(http, &p, id, &mut formats, &mut duration).await;
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("CDA: no video file on this page"));
    }
    let ld = json_ld(&page).into_iter().find(|v| jstr(v, &["@type"]).is_some_and(|t| t == "VideoObject"));
    let uploader = search(
        &page,
        &[r#"(?s)<(?:span|meta)[^>]+itemprop=["']author["'][^>]*>.*?<(?:span|meta)[^>]+itemprop=["']name["'][^>]*>([^<]+)</"#],
    )
    .map(|s| html_unescape(s.trim()));
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title: meta(&page, &["og:title"]).or_else(|| ld.as_ref().and_then(|l| jstr(l, &["name"]))).unwrap_or_else(|| id.to_string()),
        extractor: "CDA".into(),
        webpage_url: url.into(),
        description: meta(&page, &["og:description"]),
        uploader,
        thumbnail: meta(&page, &["og:image"]),
        duration: duration.or_else(|| ld.as_ref().and_then(|l| jstr(l, &["duration"])).and_then(|d| parse_duration(&d))),
        age_limit: Some(if adult { 18 } else { 0 }),
        formats,
        ..Default::default()
    }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Video(id) => video(http, &id, url).await,
        Kind::Folder(channel, id) => {
            let (_, page) = http.get_text(url, &[]).await?;
            let re = crate::extract::util::regex_cached(r#"<a[^>]+href="/video/([0-9a-z]+)""#).unwrap();
            let mut entries: Vec<Entry> = Vec::new();
            for n in 1..=200 {
                let p = match http.get_text(&format!("{BASE}/{channel}/folder/{id}/vfilm/{n}"), &[]).await {
                    Ok((_, p)) => p,
                    Err(e) if e.code == "NOT_FOUND" => break,
                    Err(e) => return Err(e),
                };
                let before = entries.len();
                for c in re.captures_iter(&p) {
                    let vid = c[1].to_string();
                    if entries.iter().any(|e| e.id.as_deref() == Some(&vid)) {
                        continue;
                    }
                    entries.push(Entry { url: format!("{BASE}/video/{vid}"), id: Some(vid), ..Default::default() });
                }
                if entries.len() == before {
                    break;
                }
            }
            Ok(Extracted::Playlist(Playlist {
                title: meta(&page, &["og:title"]).unwrap_or_else(|| id.clone()),
                id,
                extractor: "CDAFolder".into(),
                webpage_url: url.into(),
                uploader: Some(channel),
                entries,
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(kind("http://www.cda.pl/video/5749950c"), Some(Kind::Video("5749950c".into())));
        assert_eq!(kind("http://ebd.cda.pl/0x0/5749950c"), Some(Kind::Video("5749950c".into())));
        assert_eq!(kind("https://m.cda.pl/video/617297677"), Some(Kind::Video("617297677".into())));
        assert_eq!(kind("https://www.cda.pl/domino264/folder/31188385"), Some(Kind::Folder("domino264".into(), "31188385".into())));
        assert_eq!(kind("https://m.cda.pl/smiechawaTV/folder/2664592/vfilm"), Some(Kind::Folder("smiechawaTV".into(), "2664592".into())));
        assert!(!matches("https://www.cda.pl/premium"));
    }

    #[test]
    fn file_links() {
        assert_eq!(rot13("uggcf://"), "https://");
        assert_eq!(file_link("uggcf://k.pqn.cy/n/ovanqp.zc4"), "https://x.cda.pl/a/bin.mp4");
        // Each printable character c goes to 33 + (c + 14) % 94: the inverse of the player's encoding.
        let enc: String = "vwaw.cda.pl/abc".chars().map(|c| char::from_u32(33 + ((c as u32) + 94 - 33 - 47) % 94).unwrap()).collect();
        assert_eq!(decrypt_file(&format!("{enc}_XDDD")), "https://vwaw.cda.pl/abc.mp4");
        assert_eq!(file_link("https://a/b.mp4"), "https://a/b.mp4");
    }
}
