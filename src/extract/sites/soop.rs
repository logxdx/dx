//! SOOP (formerly AfreecaTV) VODs (`vod.sooplive.com/player/<n>`, `/PLAYER/STATION/<n>`, old `afreecatv.com` links):
//! the mobile station API lists the VOD's files, each an HLS playlist. A VOD in several files is a playlist of its parts
//! (`.../player/<n>#part=<k>`).

use crate::extract::util::{host, jnum, jstr, path_parts, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Thumbnail};
use serde_json::Value;

pub fn matches(url: &str) -> bool {
    vod_id(url).is_some()
}

fn vod_id(url: &str) -> Option<String> {
    let h = host(url);
    if !matches!(h.as_str(), "vod.sooplive.com" | "vod.sooplive.co.kr" | "vod.afreecatv.com") {
        return None;
    }
    let p = path_parts(url);
    let parts: Vec<&str> = p.iter().map(String::as_str).collect();
    let id = match parts.as_slice() {
        [player, id] if player.eq_ignore_ascii_case("player") => *id,
        [player, station, id] if player.eq_ignore_ascii_case("player") && station.eq_ignore_ascii_case("station") => *id,
        _ => return None,
    };
    (!id.is_empty() && id.chars().all(|c| c.is_ascii_digit())).then(|| id.to_string())
}

/// The part asked for with `#part=<k>` (1-based).
fn part(url: &str) -> Option<usize> {
    url.split_once("#part=").and_then(|(_, k)| k.parse().ok()).filter(|k| *k >= 1)
}

/// `2017-04-11 16:57:45` in Korean time.
fn kst(s: &str) -> Option<i64> {
    unix_from_iso(&format!("{}+09:00", s.trim().replace(' ', "T")))
}

fn files(data: &Value) -> Vec<Value> {
    data["files"].as_array().into_iter().flatten().filter(|f| jstr(f, &["file"]).is_some_and(|u| u.starts_with("http"))).cloned().collect()
}

fn formats_for(file: &Value) -> Vec<Format> {
    let u = jstr(file, &["file"]).unwrap_or_default();
    let mut out = Vec::new();
    if u.contains(".m3u8") {
        out.push(Format::hls("hls", &u));
    } else {
        out.push(Format::http("http", &u, "mp4"));
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = vod_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let page = format!("https://vod.sooplive.com/player/{id}");
    let text = http
        .post_form("https://api.m.sooplive.com/station/video/a/view", &[("nTitleNo", &id), ("nApiLevel", "10")], &[("Referer", &page)])
        .await?;
    let r: Value = serde_json::from_str(&text).map_err(|e| ExtractError::parse(format!("SOOP: not JSON ({e})")))?;
    let data = &r["data"];
    match jnum(data, &["code"]).map(|c| c as i64) {
        Some(-6221) => return Err(ExtractError::unavailable("SOOP: the VOD does not exist")),
        Some(-6205) => return Err(ExtractError::unavailable("SOOP: this VOD is private")),
        Some(c) if c < 0 => return Err(ExtractError::unavailable(format!("SOOP: {}", jstr(data, &["message"]).unwrap_or_else(|| format!("error {c}"))))),
        _ => {}
    }
    let files = files(data);
    if files.iter().any(|f| jstr(f, &["drm_apply_yn"]).as_deref() == Some("Y")) {
        return Err(ExtractError::drm("SOOP"));
    }
    if jstr(data, &["sub_upload_type"]).is_some() {
        return Err(ExtractError::login("SOOP: this VOD is for subscribers only"));
    }
    if files.is_empty() {
        if jstr(data, &["adult_status"]).as_deref() == Some("notLogin") {
            return Err(ExtractError::login("SOOP: only signed-in adults can watch this VOD (--cookies)"));
        }
        return Err(ExtractError::unavailable("SOOP returned no files for this VOD"));
    }
    let title = jstr(data, &["title"]).or_else(|| jstr(data, &["full_title"])).unwrap_or_else(|| id.clone());
    let thumb = jstr(data, &["thumb"]).filter(|t| t.starts_with("http"));
    let base = Media {
        title: title.clone(),
        extractor: "soop".into(),
        uploader: jstr(data, &["writer_nick"]),
        uploader_id: jstr(data, &["bj_id"]),
        description: jstr(data, &["content"]).map(|c| c.trim().to_string()).filter(|c| !c.is_empty()),
        view_count: jnum(data, &["view_cnt"]).map(|x| x as u64),
        like_count: jnum(data, &["recommend_cnt"]).map(|x| x as u64),
        age_limit: jnum(data, &["grade"]).map(|g| if g >= 19.0 { 18 } else { 0 }),
        tags: jstr(data, &["hashtags"]).map(|t| t.split(',').map(str::to_string).filter(|t| !t.is_empty()).collect()).unwrap_or_default(),
        thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), width: None, height: None }).collect(),
        thumbnail: thumb,
        ..Default::default()
    };
    let one = |k: usize, f: &Value| {
        let ts = jstr(f, &["file_start"]).and_then(|s| kst(&s));
        Media {
            id: jstr(f, &["file_info_key"]).unwrap_or_else(|| format!("{id}_{k}")),
            title: if files.len() > 1 { format!("{title} (part {k})") } else { title.clone() },
            webpage_url: if files.len() > 1 { format!("{page}#part={k}") } else { page.clone() },
            duration: jnum(f, &["duration"]).map(|d| d / 1000.0),
            timestamp: ts,
            upload_date: ts.map(crate::extract::util::date_from_unix),
            formats: formats_for(f),
            ..base.clone()
        }
    };
    if let Some(k) = part(url) {
        let f = files.get(k - 1).ok_or_else(|| ExtractError::unavailable(format!("SOOP: this VOD has no part {k}")))?;
        return Ok(Extracted::Video(one(k, f)));
    }
    if files.len() == 1 {
        return Ok(Extracted::Video(one(1, &files[0])));
    }
    Ok(Extracted::Playlist(Playlist {
        id: id.clone(),
        title: title.clone(),
        extractor: "soop".into(),
        webpage_url: page.clone(),
        uploader: base.uploader.clone(),
        entries: files
            .iter()
            .enumerate()
            .map(|(i, f)| Entry {
                url: format!("{page}#part={}", i + 1),
                id: jstr(f, &["file_info_key"]),
                title: Some(format!("{title} (part {})", i + 1)),
                duration: jnum(f, &["duration"]).map(|d| d / 1000.0),
                uploader: base.uploader.clone(),
            })
            .collect(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_parts_and_times() {
        assert_eq!(vod_id("https://vod.sooplive.com/player/192805325").as_deref(), Some("192805325"));
        assert_eq!(vod_id("https://vod.sooplive.com/PLAYER/STATION/20515605").as_deref(), Some("20515605"));
        assert_eq!(vod_id("https://vod.afreecatv.com/player/97267690").as_deref(), Some("97267690"));
        assert_eq!(vod_id("https://vod.sooplive.com/player/192805325/catchstory"), None);
        assert_eq!(part("https://vod.sooplive.com/player/1#part=2"), Some(2));
        assert_eq!(part("https://vod.sooplive.com/player/1"), None);
        assert_eq!(kst("2017-04-11 16:57:45"), Some(1491897465));
    }
}
