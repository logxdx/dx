//! Sohu Video (`tv.sohu.com/<date>/n<id>.shtml`, `my.tv.sohu.com/us/<user>/<id>.shtml`, `tv.sohu.com/v/<base64>.html`):
//! the page's `vid`, the player's video API for each definition, then the dispatcher (`allot`) for each clip's file.
//! A video stored in several clips is a playlist of its parts (`#part=N`). Licensed shows play only in mainland China
//! (`GEO_BLOCKED`).

use crate::extract::util::{base64_decode, enc, host, jnum, jstr, meta, path_parts};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

/// (video id, whether it is a user upload on my.tv, the page to read).
fn target(url: &str) -> Option<(String, bool, String)> {
    if !url.starts_with("http") {
        return None;
    }
    let h = host(url);
    let p = path_parts(url);
    let base = url.split('#').next().unwrap_or(url);
    match h.as_str() {
        // `tv.sohu.com/v/<base64 of the path>.html`
        "tv.sohu.com" if p.len() == 2 && p[0] == "v" => {
            let b64 = p[1].strip_suffix(".html")?;
            let path = String::from_utf8(base64_decode(b64)?).ok()?;
            let path = path.trim_start_matches('/');
            let mytv = !is_tv_path(path);
            let page = format!("http://{}.sohu.com/{path}", if mytv { "my.tv" } else { "tv" });
            let (id, inner_mytv, _) = target(&page)?;
            (inner_mytv == mytv).then(|| (id, mytv, base.to_string()))
        }
        "tv.sohu.com" | "my.tv.sohu.com" if p.len() >= 2 => {
            let mytv = h == "my.tv.sohu.com";
            let file = p.last()?.strip_suffix(".shtml")?;
            let id = if mytv { file } else { file.strip_prefix('n')? };
            (!id.is_empty() && id.chars().all(|c| c.is_ascii_digit())).then(|| (id.to_string(), mytv, base.to_string()))
        }
        _ => None,
    }
}

/// `20130724/n382479172.shtml`: a show on tv.sohu.com (else a user upload on my.tv).
fn is_tv_path(path: &str) -> bool {
    let mut it = path.splitn(2, '/');
    let (Some(a), Some(b)) = (it.next(), it.next()) else { return false };
    !a.is_empty() && a.chars().all(|c| c.is_ascii_digit()) && b.strip_prefix('n').and_then(|b| b.strip_suffix(".shtml")).is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
}

pub fn matches(url: &str) -> bool {
    target(url).is_some()
}

fn part_of(url: &str) -> Option<usize> {
    url.split_once("#part=").and_then(|(_, n)| n.parse().ok()).filter(|n| *n >= 1)
}

async fn video_data(http: &Http, vid: &str, mytv: bool) -> Result<Value> {
    let u = if mytv {
        format!("http://my.tv.sohu.com/play/videonew.do?vid={}", enc(vid))
    } else {
        format!("http://hot.vrs.sohu.com/vrs_flash.action?vid={}", enc(vid))
    };
    http.get_json(&u, &[]).await
}

/// The file of clip `i` of one definition, from the dispatcher.
async fn clip_url(http: &Http, d: &Value, i: usize) -> Result<String> {
    let allot = jstr(d, &["allot"]).ok_or_else(|| ExtractError::parse("Sohu: no dispatcher"))?;
    let data = &d["data"];
    let clip = [&data["clipsURL"], &data["mp4PlayUrl"]]
        .iter()
        .find_map(|a| a.get(i).and_then(Value::as_str).filter(|s| s.starts_with("http")).map(str::to_string))
        .ok_or_else(|| ExtractError::parse(format!("Sohu: no link for clip {}", i + 1)))?;
    let su = data["su"].get(i).and_then(Value::as_str).unwrap_or_default().to_string();
    let mut nid: Option<String> = None;
    for _ in 0..5 {
        let mut q = format!("prot=9&file={}&new={}&prod=h5n&rb=1", enc(&clip), enc(&su));
        if let Some(n) = &nid {
            q += &format!("&idc={}", enc(n));
        }
        let r = http.get_json(&format!("http://{allot}/?{q}"), &[]).await?;
        let u = jstr(&r, &["url"]).unwrap_or_default();
        if !u.is_empty() && !u.contains("newflv.sohu.ccgslb.net") {
            return Ok(u);
        }
        nid = jstr(&r, &["nid"]);
    }
    Err(ExtractError::unavailable("Sohu's dispatcher gave no file for this video"))
}

const DEFINITIONS: &[&str] = &["nor", "high", "super", "ori", "h2644k", "h2654k"];

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (id, mytv, page) = target(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let part = part_of(url);
    let (_, html) = http.get_text(&page, &[]).await?;
    static VID: OnceLock<Regex> = OnceLock::new();
    let re = VID.get_or_init(|| Regex::new(r#"var vid ?= ?["'](\d+)["']"#).unwrap());
    let vid = re.captures(&html).map(|c| c[1].to_string()).ok_or_else(|| ExtractError::unavailable("Sohu: this page has no video"))?;
    let title = meta(&html, &["og:title"])
        .map(|t| t.trim_end_matches(" - 搜狐视频").trim_end_matches(" - 高清正版在线观看").to_string())
        .unwrap_or_else(|| id.clone());
    let main = video_data(http, &vid, mytv).await?;
    if main["play"].as_i64() != Some(1) {
        if main["status"].as_i64() == Some(12) {
            return Err(ExtractError::unavailable("Sohu: there's something wrong with this video"));
        }
        return Err(ExtractError::new("GEO_BLOCKED", "Sohu: this video is only licensed to viewers in mainland China"));
    }
    let blocks = jnum(&main, &["data", "totalBlocks"]).unwrap_or(1.0).max(1.0) as usize;
    let thumbnail = jstr(&main, &["data", "coverImg"]);
    let uploader = jstr(&main, &["wm_data", "wm_username"]);
    if blocks > 1 && part.is_none() {
        let durations = main["data"]["clipsDuration"].as_array().cloned().unwrap_or_default();
        return Ok(Extracted::Playlist(Playlist {
            id: id.clone(),
            title: title.clone(),
            extractor: "Sohu".into(),
            webpage_url: page.clone(),
            uploader,
            entries: (1..=blocks)
                .map(|n| Entry {
                    url: format!("{page}#part={n}"),
                    id: Some(format!("{id}_part{n}")),
                    title: Some(format!("{title} (part {n})")),
                    duration: durations.get(n - 1).and_then(Value::as_f64),
                    uploader: None,
                })
                .collect(),
        }));
    }
    let i = part.unwrap_or(1) - 1;
    if i >= blocks {
        return Err(ExtractError::unavailable(format!("Sohu: this video has only {blocks} parts")));
    }
    let mut formats = Vec::new();
    for (rank, def) in DEFINITIONS.iter().enumerate() {
        let Some(v) = jstr(&main, &["data", &format!("{def}Vid")]).filter(|v| !v.is_empty() && v != "0") else { continue };
        let d = if v == vid { main.clone() } else {
            match video_data(http, &v, mytv).await {
                Ok(d) => d,
                Err(_) => continue,
            }
        };
        let Ok(u) = clip_url(http, &d, i).await else { continue };
        let data = &d["data"];
        let mut f = Format::http(def, &u, "mp4");
        f.filesize = data["clipsBytes"].get(i).and_then(|b| b.as_u64().or_else(|| b.as_str().and_then(|s| s.parse().ok())));
        f.width = jnum(data, &["width"]).map(|x| x as u32);
        f.height = jnum(data, &["height"]).map(|x| x as u32);
        f.fps = jnum(data, &["fps"]).filter(|f| *f > 0.0);
        f.preference = Some(rank as i32);
        formats.push(f);
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Sohu gave no playable file for this video"));
    }
    let duration = main["data"]["clipsDuration"].get(i).and_then(Value::as_f64);
    Ok(Extracted::Video(Media {
        id: if blocks > 1 { format!("{id}_part{}", i + 1) } else { id.clone() },
        title: if blocks > 1 { format!("{title} (part {})", i + 1) } else { title },
        extractor: "Sohu".into(),
        webpage_url: page,
        uploader,
        thumbnail,
        duration,
        tags: jstr(&main, &["data", "tag"]).map(|t| t.split_whitespace().map(str::to_string).collect()).unwrap_or_default(),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        let t = |u: &str| target(u).map(|(id, mytv, _)| (id, mytv));
        assert_eq!(t("http://tv.sohu.com/20130724/n382479172.shtml#super"), Some(("382479172".into(), false)));
        assert_eq!(t("http://my.tv.sohu.com/us/232799889/78693464.shtml"), Some(("78693464".into(), true)));
        assert_eq!(t("http://my.tv.sohu.com/pl/8384802/78910339.shtml"), Some(("78910339".into(), true)));
        assert_eq!(t("https://tv.sohu.com/v/MjAyMzA2MTQvbjYwMTMxNTE5Mi5zaHRtbA==.html"), Some(("601315192".into(), false)));
        assert_eq!(t("https://tv.sohu.com/v/dXMvMjMyNzk5ODg5Lzc4NjkzNDY0LnNodG1s.html"), Some(("78693464".into(), true)));
        assert_eq!(t("https://tv.sohu.com/v/dXMvMjQyNTYyMTYzLzc4OTEwMzM5LnNodG1s.html?src=pl"), Some(("78910339".into(), true)));
        assert_eq!(t("http://tv.sohu.com/20130724/382479172.shtml"), None);
        assert_eq!(t("http://tv.sohu.com/"), None);
        assert_eq!(part_of("http://my.tv.sohu.com/us/1/2.shtml#part=3"), Some(3));
        assert_eq!(part_of("http://my.tv.sohu.com/us/1/2.shtml"), None);
    }
}
