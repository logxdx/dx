//! Tarang Plus, Odia TV (yt-dlp's TarangPlusVideo, TarangPlusEpisodes, TarangPlusPlaylist):
//! `tarangplus.in/<section>/<show>/<episode>` and `tarangplus.in/movies/<slug>` are videos: the player iframe's
//! `contenturl=` query holds the HLS link AES-CBC encrypted (zero IV) with the key it carries itself (`|key=...`),
//! next to the id, title and poster. `tarangplus.in/<section>/<show>/episodes` pages through the show's episode
//! JSON (`?page_no=N`), and `tarangplus.in/<list>/all` lists the links of its `item` cards.

use super::common::{attrs, clean_html, element_by_class, hidden_inputs, link, playlist, rx, search};
use crate::extract::util::{base64_decode, html_unescape, json_ld, jstr, url_join};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use std::collections::BTreeMap;

const BASE: &str = "https://tarangplus.in";
const PAGE_SIZE: usize = 20;
const MAX_PAGES: usize = 200;

#[derive(Debug, PartialEq)]
enum Kind {
    Video(String),
    Episodes(String, String),
    List(String),
}

fn parse(url: &str) -> Option<Kind> {
    if let Some(c) = rx(r"^https?://(?:www\.)?tarangplus\.in/([^#?/]+)/([^#?/]+)/episodes/?(?:$|[?#])").captures(url) {
        return Some(Kind::Episodes(c[1].to_string(), c[2].to_string()));
    }
    if let Some(c) = rx(r"^https?://(?:www\.)?tarangplus\.in/([^#?/]+)/all/?(?:$|[?#])").captures(url) {
        return Some(Kind::List(c[1].to_string()));
    }
    let c = rx(r"^https?://(?:www\.)?tarangplus\.in/(?:movies|[^#?/]+/[^#?/]+)/([^#?/]+)").captures(url)?;
    (&c[1] != "episodes").then(|| Kind::Video(c[1].to_string()))
}

pub fn matches(url: &str) -> bool {
    parse(url).is_some()
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let hex = |c: u8| (c as char).to_digit(16);
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// AES-CBC with a zero IV, the padding bytes stripped as yt-dlp does.
fn decrypt(data_b64: &str, key_b64: &str) -> Option<String> {
    use aes::cipher::{block_padding::NoPadding, BlockDecryptMut, KeyIvInit};
    let key = base64_decode(key_b64)?;
    let data = base64_decode(data_b64)?;
    let iv = [0u8; 16];
    let plain = match key.len() {
        16 => cbc::Decryptor::<aes::Aes128>::new_from_slices(&key, &iv).ok()?.decrypt_padded_vec_mut::<NoPadding>(&data).ok()?,
        24 => cbc::Decryptor::<aes::Aes192>::new_from_slices(&key, &iv).ok()?.decrypt_padded_vec_mut::<NoPadding>(&data).ok()?,
        32 => cbc::Decryptor::<aes::Aes256>::new_from_slices(&key, &iv).ok()?.decrypt_padded_vec_mut::<NoPadding>(&data).ok()?,
        _ => return None,
    };
    let s = String::from_utf8_lossy(&plain).into_owned();
    Some(s.trim_end_matches(|c: char| (c as u32) < 0x20).to_string())
}

/// The encrypted link and the `|k=v` attributes of the player iframe's `contenturl=`.
fn content_param(html: &str) -> Option<(String, BTreeMap<String, String>)> {
    let src = rx(r"(?is)<iframe\b[^>]*>")
        .find_iter(html)
        .filter_map(|m| attrs(m.as_str()).get("src").cloned())
        .find(|s| rx(r"[?&]contenturl=.+").is_match(s))?;
    let content = search(&src, &[r"[?&]contenturl=(.+)"])?;
    let (enc, rest) = content.split_once('|').unwrap_or((&content, ""));
    let mut meta = BTreeMap::new();
    // `k=v` pairs separated by `|`, a value running until the next `|name=`.
    let marks: Vec<(usize, usize, String)> = rx(r"(?:^|\|)([a-z_]+)=").captures_iter(rest).map(|c| (c.get(0).unwrap().start(), c.get(0).unwrap().end(), c[1].to_string())).collect();
    for (i, (_, vstart, k)) in marks.iter().enumerate() {
        let vend = marks.get(i + 1).map(|m| m.0).unwrap_or(rest.len());
        if *vstart <= vend {
            meta.insert(k.clone(), rest[*vstart..vend].to_string());
        }
    }
    Some((enc.to_string(), meta))
}

async fn video(http: &Http, url: &str, display_id: &str) -> Result<Extracted> {
    let (_, html) = http.get_text(url, &[]).await?;
    let (enc, meta) = content_param(&html).ok_or_else(|| {
        ExtractError::parse("Tarang Plus: no player iframe on the page (the site now renders its pages in the browser, which dx can't read)")
    })?;
    let key = meta.get("key").ok_or_else(|| ExtractError::parse("Tarang Plus: the player link has no key"))?;
    let m3u8 = decrypt(&enc, key).map(|s| percent_decode(&s)).filter(|u| u.starts_with("http")).ok_or_else(|| ExtractError::parse("Tarang Plus: could not decrypt the stream link"))?;
    let hidden = hidden_inputs(&html);
    let ld = json_ld(&html).into_iter().find(|v| v["@type"].as_str().is_some_and(|t| t.contains("Video") || t == "Movie" || t == "Episode")).unwrap_or_default();
    let id = meta.get("content_id").or(hidden.get("content_id")).cloned().unwrap_or_else(|| display_id.to_string());
    Ok(Extracted::Video(Media {
        title: meta.get("title").cloned().or_else(|| jstr(&ld, &["name"])).map(|t| html_unescape(&t)).unwrap_or_else(|| display_id.to_string()),
        id,
        extractor: "tarangplus:video".into(),
        webpage_url: url.into(),
        description: jstr(&ld, &["description"]),
        thumbnail: meta.get("image").filter(|i| i.starts_with("http")).cloned().or_else(|| jstr(&ld, &["thumbnailUrl"])),
        tags: hidden.get("genre").filter(|g| !g.is_empty()).cloned().into_iter().collect(),
        formats: vec![Format::hls("hls", &m3u8)],
        ..Default::default()
    }))
}

/// The episode paths of one page of a show's episode JSON (`items` strings, the 4th `$` field).
fn episode_paths(page: &serde_json::Value) -> Vec<String> {
    page["items"].as_array().into_iter().flatten().filter_map(|i| i.as_str()?.split('$').nth(3).map(str::to_string)).collect()
}

fn list_links(html: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut rest = html;
    while let Some(m) = rx(r#"(?is)<[a-z][\w-]*\b[^>]*\sclass\s*=\s*["'](?:[^"']*\s)?item(?:\s[^"']*)?["'][^>]*>"#).find(rest) {
        let after = &rest[m.start()..];
        let Some(card) = element_by_class(after, "item") else { break };
        for a in rx(r"(?is)<a\b[^>]*>").find_iter(&card) {
            if let Some(h) = attrs(a.as_str()).get("href").filter(|h| h.len() > 1 && h.starts_with('/')) {
                let u = url_join(BASE, h);
                if !out.contains(&u) {
                    out.push(u);
                }
            }
        }
        rest = &rest[m.end()..];
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match parse(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Video(id) => video(http, url, &id).await,
        Kind::Episodes(section, id) => {
            let series = format!("{BASE}/{section}/{id}");
            let title = http.get_text(&series, &[]).await.ok().and_then(|(_, h)| hidden_inputs(&h).get("title").cloned());
            let mut entries = Vec::new();
            for page in 0..MAX_PAGES {
                let data = match http.get_json(&format!("{series}/episodes?page_no={page}"), &[]).await {
                    Ok(d) => d,
                    Err(e) if page == 0 => {
                        return Err(if e.code == "EXTRACT_FAILED" {
                            ExtractError::parse("Tarang Plus: the episode list is not JSON (the site now renders its pages in the browser, which dx can't read)")
                        } else {
                            e
                        })
                    }
                    Err(_) => break,
                };
                let paths = episode_paths(&data);
                let n = paths.len();
                entries.extend(paths.iter().map(|p| link(&url_join(BASE, p))));
                if n < PAGE_SIZE {
                    break;
                }
            }
            Ok(playlist("tarangplus:episodes", &id, title, url, entries))
        }
        Kind::List(id) => {
            let (_, html) = http.get_text(url, &[]).await?;
            let title = search(&html, &[r#"(?is)\sid=["']al_title["'][^>]*>(.*?)</"#]).map(|t| clean_html(&t));
            let entries: Vec<_> = list_links(&html).iter().map(|u| link(u)).collect();
            if entries.is_empty() {
                return Err(ExtractError::parse("Tarang Plus: no items on the page (the site now renders its pages in the browser, which dx can't read)"));
            }
            Ok(playlist("tarangplus:playlist", &id, title, url, entries))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls() {
        assert_eq!(parse("https://tarangplus.in/tarangaplus-originals/khitpit/khitpit-ep-10"), Some(Kind::Video("khitpit-ep-10".into())));
        assert_eq!(parse("https://tarangplus.in/movies/swayambara"), Some(Kind::Video("swayambara".into())));
        assert_eq!(parse("https://tarangplus.in/tarangaplus-originals/balijatra/episodes"), Some(Kind::Episodes("tarangaplus-originals".into(), "balijatra".into())));
        assert_eq!(parse("https://tarangplus.in/chhota-jaga/all"), Some(Kind::List("chhota-jaga".into())));
        assert!(!matches("https://tarangplus.in/"));
        assert!(!matches("https://tarangplus.in/shows/"));
    }

    #[test]
    fn decrypt_and_parse() {
        use aes::cipher::{block_padding::Pkcs7, BlockEncryptMut, KeyIvInit};
        let key = [7u8; 16];
        let plain = b"https%3A%2F%2Fhls.tarangplus.in%2Fvod%2Fx%2Fmaster.m3u8";
        let ct = cbc::Encryptor::<aes::Aes128>::new_from_slices(&key, &[0u8; 16]).unwrap().encrypt_padded_vec_mut::<Pkcs7>(plain);
        let (ct64, key64) = (crate::extract::ws::b64(&ct), crate::extract::ws::b64(&key));
        let html = format!(r#"<iframe class="p" src="https://player.tarangplus.in/?contenturl={ct64}|key={key64}|content_id=123|title=Khitpit | Ep 10|image=https://hls.tarangplus.in/t.jpg"></iframe>"#);
        let (enc, meta) = content_param(&html).unwrap();
        assert_eq!(meta.get("title").map(String::as_str), Some("Khitpit | Ep 10"));
        assert_eq!(meta.get("content_id").map(String::as_str), Some("123"));
        assert_eq!(percent_decode(&decrypt(&enc, meta.get("key").unwrap()).unwrap()), "https://hls.tarangplus.in/vod/x/master.m3u8");
        assert_eq!(episode_paths(&json!({"items": ["a$b$c$/tarang-serials/bada-bohu/bada-bohu-ep-233$e", 5]})), vec!["/tarang-serials/bada-bohu/bada-bohu-ep-233"]);
        let l = r#"<div class="item"><a href="/chhota-jaga/ep-1"><img></a></div><div class="item big"><a href="/chhota-jaga/ep-2">x</a><a href="/">h</a></div>"#;
        assert_eq!(list_links(l), vec!["https://tarangplus.in/chhota-jaga/ep-1", "https://tarangplus.in/chhota-jaga/ep-2"]);
    }
}
