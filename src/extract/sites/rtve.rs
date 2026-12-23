//! RTVE Play (`rtve.es/play/videos/<programme>/<slug>/<id>/`, the older `alacarta` and `filmoteca` links, RTVE
//! Infantil, and `rtve.es/play/audios/...`). The player's stream list hides in a PNG image (`ztnr/.../<id>.png`) whose
//! text chunks spell the URLs in a per-image alphabet, decoded here as yt-dlp (and the player script) does; the HLS,
//! DASH and MP4 links come out of it, and the subtitles from the API. Also the live channels (`rtve.es/directo/<ch>`,
//! `rtve.es/play/videos/directo/.../<ch>`), programme pages (`rtve.es/play/videos/<programme>/`, every video through
//! the programme API) and the old `rtve.es/television/<date>/<slug>/<id>.shtml` pages (which point to a Play video).

use crate::extract::util::{base64_decode, date_from_unix, host, html_title, html_unescape, jnum, jstr, json_ld, meta, path_parts, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle, Thumbnail};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

/// (media type `videos`/`audios`, id).
fn ids(url: &str) -> Option<(&'static str, String)> {
    if host(url) != "rtve.es" {
        return None;
    }
    let p = path_parts(url);
    let s = |i: usize| p.get(i).map(String::as_str);
    let num = |x: Option<&str>| x.filter(|x| x.len() >= 5 && x.chars().all(|c| c.is_ascii_digit())).map(str::to_string);
    let p = if s(0) == Some("m") { p[1..].to_vec() } else { p };
    let s = |i: usize| p.get(i).map(String::as_str);
    match (s(0), s(1)) {
        (Some("alacarta" | "play"), Some("videos")) if s(2) != Some("directo") => Some(("videos", num(s(4))?)),
        (Some("alacarta" | "play"), Some("audios")) => Some(("audios", num(s(4))?)),
        (Some("filmoteca"), _) => Some(("videos", num(p.last().map(String::as_str))?)),
        (Some("infantil"), Some("serie")) if s(3) == Some("video") => Some(("videos", num(s(5))?)),
        _ => None,
    }
}

/// The other RTVE page kinds.
#[derive(Debug, PartialEq)]
enum Page {
    /// A live channel page (its slug).
    Live(String),
    /// A programme page on RTVE Play (its slug).
    Program(String),
    /// An old `television/<date>/<slug>/<id>.shtml` page.
    Television,
}

fn page(url: &str) -> Option<Page> {
    if host(url) != "rtve.es" {
        return None;
    }
    let p = path_parts(url);
    let s: Vec<&str> = p.iter().map(String::as_str).collect();
    let slug = |x: &str| !x.is_empty() && x.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    match s.as_slice() {
        ["directo", ch, ..] if slug(ch) => Some(Page::Live(ch.to_string())),
        ["play", "videos", "directo", ch] if slug(ch) => Some(Page::Live(ch.to_string())),
        ["play", "videos", "directo", _, ch] if slug(ch) => Some(Page::Live(ch.to_string())),
        ["play", "videos", prog] if slug(prog) && *prog != "directo" => Some(Page::Program(prog.to_string())),
        ["television", _, _, last] if last.len() > 6 && last.ends_with(".shtml") && last[..last.len() - 6].chars().all(|c| c.is_ascii_digit()) => {
            Some(Page::Television)
        }
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    ids(url).is_some() || page(url).is_some()
}

/// The alphabet hidden in a text chunk's first half: every few characters, the gap growing 1, 2, 3, 0, 1, ...
fn alphabet(data: &[u8]) -> Vec<char> {
    let mut out = Vec::new();
    let (mut e, mut d) = (0u32, 0u32);
    for &b in data {
        if d == 0 {
            out.push(b as char);
            e = (e + 1) % 4;
            d = e;
        } else {
            d -= 1;
        }
    }
    out
}

/// The URL spelled by pairs of digits (alphabet indexes) spread through `data`.
fn spell(alpha: &[char], data: &[u8]) -> Option<String> {
    let mut url = String::new();
    let (mut f, mut e, mut b, mut l) = (0, 3u32, 1u32, 0usize);
    for &c in data {
        let digit = (c as char).to_digit(10);
        if f == 0 {
            l = digit? as usize * 10;
            f = 1;
        } else if e == 0 {
            l += digit? as usize;
            url.push(*alpha.get(l)?);
            e = (b + 3) % 4;
            f = 0;
            b += 1;
        } else {
            e -= 1;
        }
    }
    Some(url)
}

/// (quality label, URL) for every stream in the player's base64 PNG.
fn decode_png(b64: &str) -> Vec<(String, String)> {
    let Some(png) = base64_decode(b64.trim()) else { return Vec::new() };
    let mut out = Vec::new();
    let mut i = 8;
    while i + 8 <= png.len() {
        let len = u32::from_be_bytes([png[i], png[i + 1], png[i + 2], png[i + 3]]) as usize;
        let kind = &png[i + 4..i + 8];
        if kind == b"IEND" || i + 8 + len > png.len() {
            break;
        }
        if kind == b"tEXt" {
            let data: Vec<u8> = png[i + 8..i + 8 + len].iter().copied().filter(|b| *b != 0).collect();
            if let Some(hash) = data.iter().position(|b| *b == b'#') {
                let (alpha_data, rest) = (&data[..hash], &data[hash + 1..]);
                // `<quality>%%<url data>`; the quality may be empty.
                let split = rest.windows(2).rposition(|w| w == b"%%");
                let (quality, url_data) = match split {
                    Some(k) => (String::from_utf8_lossy(&rest[..k]).into_owned(), &rest[k + 2..]),
                    None => (String::new(), rest),
                };
                if let Some(u) = spell(&alphabet(alpha_data), url_data) {
                    out.push((quality, u));
                }
            }
        }
        i += 12 + len;
    }
    out
}

/// The HLS, DASH and MP4 formats the players' PNG images list for asset `id`, and its subtitles.
async fn png_formats(http: &Http, kind: &str, id: &str) -> (Vec<Format>, BTreeMap<String, Vec<Subtitle>>) {
    let mut formats = Vec::new();
    let mut seen = Vec::new();
    for manager in ["rtveplayw", "default"] {
        let Ok((_, png)) = http.get_text(&format!("https://www.rtve.es/ztnr/movil/thumbnail/{manager}/{kind}/{id}.png?q=v2"), &[]).await else { continue };
        for (quality, u) in decode_png(&png) {
            // Both players list the same files, sometimes on another CDN host: one of each kind is enough.
            let path = u.split('?').next().unwrap_or(&u).to_ascii_lowercase();
            let key = path.rsplit('/').take(2).collect::<Vec<_>>().join("/");
            if seen.contains(&key) {
                continue;
            }
            seen.push(key);
            if path.ends_with(".m3u8") {
                formats.push(Format::hls("hls", &u));
            } else if path.ends_with(".mpd") {
                formats.push(Format::dash("dash", &u));
            } else {
                // The progressive file answers with a signed redirect; from outside Spain it is often refused.
                let Ok((file, _, _)) = http.probe(&u, &[("Range", "bytes=0-0")]).await else { continue };
                let ext = if path.ends_with(".mp3") { "mp3" } else { "mp4" };
                // Each player's list is a different rendition of the programme.
                let n = formats.iter().filter(|f: &&Format| f.protocol == crate::extract::Protocol::Https).count();
                let id = match (quality.is_empty(), n) {
                    (true, 0) => "http".to_string(),
                    (true, n) => format!("http-{}", n + 1),
                    (false, _) => format!("http-{quality}"),
                };
                let mut f = Format::http(&id, &file, ext);
                if kind == "audios" {
                    f = f.audio_only(ext);
                }
                formats.push(f);
            }
        }
    }
    let mut subtitles = BTreeMap::new();
    if kind == "videos" {
        if let Ok(s) = http.get_json(&format!("https://api2.rtve.es/api/videos/{id}/subtitulos.json"), &[]).await {
            for it in s["page"]["items"].as_array().into_iter().flatten() {
                let Some(u) = jstr(it, &["src"]) else { continue };
                let ext = if u.ends_with(".vtt") { "vtt" } else { "srt" };
                subtitles.entry(jstr(it, &["lang"]).unwrap_or_else(|| "es".into())).or_insert_with(Vec::new).push(Subtitle { url: u, ext: ext.into(), name: None });
            }
        }
    }
    (formats, subtitles)
}

/// The `data-setup` of the page's main video player.
fn player_setup(html: &str) -> Option<Value> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"<div[^>]+class="[^"]*videoPlayer[^"]*"[^>]*\sdata-setup=(?:"([^"]*)"|'([^']*)')"#).unwrap());
    let c = re.captures(html)?;
    serde_json::from_str(&html_unescape(c.get(1).or(c.get(2))?.as_str())).ok()
}

async fn extract_live(http: &Http, url: &str, slug: &str) -> Result<Extracted> {
    let (page_url, html) = http.get_text(url, &[]).await?;
    let setup = player_setup(&html).ok_or_else(|| ExtractError::unavailable("RTVE: no player on this live page"))?;
    let asset = jstr(&setup, &["idAsset"])
        .or_else(|| setup["idAsset"].as_u64().map(|n| n.to_string()))
        .ok_or_else(|| ExtractError::parse("RTVE: no asset id in the live player"))?;
    let (formats, subtitles) = png_formats(http, "videos", &asset).await;
    if formats.is_empty() {
        if setup["hasDRM"].as_bool() == Some(true) {
            return Err(ExtractError::drm("RTVE"));
        }
        return Err(ExtractError::new("GEO_BLOCKED", "RTVE: no stream for this channel (it may play only in Spain)"));
    }
    let ld = json_ld(&html).into_iter().find(|v| jstr(v, &["@type"]).is_some_and(|t| t.contains("Video") || t.contains("Broadcast")));
    let thumb = jstr(&setup, &["imagen"]);
    Ok(Extracted::Video(Media {
        id: slug.to_string(),
        title: html_title(&html).or_else(|| meta(&html, &["og:title"])).unwrap_or_else(|| slug.to_string()),
        extractor: "rtve.es:live".into(),
        webpage_url: page_url,
        description: ld.as_ref().and_then(|v| jstr(v, &["description"])).or_else(|| meta(&html, &["og:description", "description"])),
        is_live: Some(true),
        thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), width: None, height: None }).collect(),
        thumbnail: thumb,
        formats,
        subtitles,
        ..Default::default()
    }))
}

async fn extract_program(http: &Http, url: &str, slug: &str) -> Result<Extracted> {
    let (page_url, html) = http.get_text(url, &[]).await?;
    let program_id = meta(&html, &["dc.identifier"]).ok_or_else(|| ExtractError::parse("RTVE: no programme id on this page"))?;
    let mut entries = Vec::new();
    let mut page_num = 1u64;
    loop {
        let d = http.get_json(&format!("https://www.rtve.es/api/programas/{program_id}/videos?type=39816&page={page_num}&size=60"), &[]).await?;
        for v in d["page"]["items"].as_array().into_iter().flatten() {
            let Some(u) = jstr(v, &["htmlUrl"]).filter(|u| u.starts_with("http")) else { continue };
            entries.push(Entry {
                url: u,
                id: jstr(v, &["id"]),
                title: jstr(v, &["longTitle"]).or_else(|| jstr(v, &["title"])),
                duration: jnum(v, &["duration"]).map(|ms| ms / 1000.0),
                uploader: None,
            });
        }
        let total = d["page"]["totalPages"].as_u64().unwrap_or(1);
        if page_num >= total || page_num >= 200 {
            break;
        }
        page_num += 1;
    }
    Ok(Extracted::Playlist(Playlist {
        id: program_id,
        title: html_title(&html).unwrap_or_else(|| slug.to_string()),
        extractor: "rtve.es:program".into(),
        webpage_url: page_url,
        uploader: None,
        entries,
    }))
}

/// The RTVE Play link an old `television/...shtml` page points to.
fn content_url(html: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#""contentUrl"\s*:\s*"(https?://(?:www\.)?rtve\.es/[^"\\]+)"#).unwrap());
    meta(html, &["contenturl"]).or_else(|| re.captures(html).map(|c| c[1].to_string()))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match page(url) {
        Some(Page::Live(slug)) => return extract_live(http, url, &slug).await,
        Some(Page::Program(slug)) => return extract_program(http, url, &slug).await,
        Some(Page::Television) => {
            let (_, html) = http.get_text(url, &[]).await?;
            let u = content_url(&html).ok_or_else(|| ExtractError::unavailable("RTVE: this page has no video"))?;
            return Ok(Extracted::Url { url: u });
        }
        None => {}
    }
    let (kind, id) = ids(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let meta_url = if kind == "videos" {
        format!("https://www.rtve.es/api/videos/{id}/config/alacarta_videos.json")
    } else {
        format!("https://www.rtve.es/api/audios/{id}.json")
    };
    let meta: Value = http.get_json(&meta_url, &[]).await?;
    let meta = meta["page"]["items"][0].clone();
    if jstr(&meta, &["state"]).as_deref() == Some("DESPU") {
        return Err(ExtractError::unavailable("RTVE: this video is no longer available"));
    }
    let (formats, subtitles) = png_formats(http, kind, &id).await;
    if formats.is_empty() {
        return Err(ExtractError::unavailable("RTVE: no streams for this video (it may play only in Spain)"));
    }
    // `2024-07-07 10:00:00` style times, Madrid local time; taken as given.
    let ts = jstr(&meta, &["dateOfEmission"]).or_else(|| jstr(&meta, &["publicationDate"])).and_then(|s| unix_from_iso(&s.replace(' ', "T")));
    let thumb = jstr(&meta, &["thumbnail"]).or_else(|| jstr(&meta, &["image"])).or_else(|| jstr(&meta, &["imageSEO"]));
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(&meta, &["title"]).map(|t| t.trim().to_string()).unwrap_or(id.clone()),
        extractor: "rtve".into(),
        webpage_url: url.to_string(),
        description: jstr(&meta, &["description"]),
        channel: jstr(&meta, &["programTitle"]).or_else(|| jstr(&meta, &["programInfo", "title"])),
        duration: jnum(&meta, &["duration"]).map(|ms| ms / 1000.0),
        is_live: meta["live"].as_bool(),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), width: None, height: None }).collect(),
        thumbnail: thumb,
        formats,
        subtitles,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(ids("https://www.rtve.es/play/videos/telediario-1/15-horas-21-12-26/17369376/"), Some(("videos", "17369376".into())));
        assert_eq!(ids("http://www.rtve.es/alacarta/videos/la-aventura-del-saber/aventuraentornosilla/3088905/"), Some(("videos", "3088905".into())));
        assert_eq!(ids("http://www.rtve.es/filmoteca/no-do/not-1-introduccion-primer-noticiario-espanol/1465256/"), Some(("videos", "1465256".into())));
        assert_eq!(ids("https://www.rtve.es/infantil/serie/agus-lui-churros-crafts/video/gusano/7048976/"), Some(("videos", "7048976".into())));
        assert_eq!(ids("https://www.rtve.es/play/videos/directo/canales-lineales/la-1/"), None);
    }

    #[test]
    fn pages() {
        assert_eq!(page("http://www.rtve.es/directo/la-1/"), Some(Page::Live("la-1".into())));
        assert_eq!(page("https://www.rtve.es/play/videos/directo/deportes/tdp/"), Some(Page::Live("tdp".into())));
        assert_eq!(page("http://www.rtve.es/play/videos/directo/canales-lineales/la-1/"), Some(Page::Live("la-1".into())));
        assert_eq!(page("https://www.rtve.es/play/videos/saber-vivir/"), Some(Page::Program("saber-vivir".into())));
        assert_eq!(page("https://www.rtve.es/television/20091103/video-inedito-del-8o-programa/299020.shtml"), Some(Page::Television));
        assert_eq!(page("https://www.rtve.es/play/videos/telediario-1/15-horas-21-12-26/17369376/"), None);
        assert!(matches("https://www.rtve.es/play/videos/saber-vivir/"));
        let html = r#"<div class="theplayer videoPlayer x" data-setup="{&quot;idAsset&quot;:&quot;1688877&quot;,&quot;isLive&quot;:true}"></div>"#;
        assert_eq!(jstr(&player_setup(html).unwrap(), &["idAsset"]).as_deref(), Some("1688877"));
        let html = r#"<script>{"contentUrl": "https://www.rtve.es/play/videos/el-coro-de-la-carcel/coro-carcel-clase-inedita/572515/"}</script>"#;
        assert_eq!(content_url(html).as_deref(), Some("https://www.rtve.es/play/videos/el-coro-de-la-carcel/coro-carcel-clase-inedita/572515/"));
    }

    #[test]
    fn png_alphabet() {
        // Alphabet: take one char, skip 1, take, skip 2, take, skip 3, take, skip 0, ...
        assert_eq!(alphabet(b"aXbXXcXXXdeXf"), vec!['a', 'b', 'c', 'd', 'e', 'f']);
        // Digits: the tens digit, then a gap of 3 (later 0, 1, 2, 3, 0, ...) before the units digit.
        let alpha: Vec<char> = "abcdefghijklmnopqrstuvwxyz".chars().collect();
        assert_eq!(spell(&alpha, b"0xxx701").as_deref(), Some("hb"));
    }
}
