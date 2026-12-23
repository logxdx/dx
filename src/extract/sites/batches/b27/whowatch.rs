//! WhoWatch ふわっち (`whowatch.tv/viewer/<id>` live, `whowatch.tv/archives/<id>` recordings): the lives API gives the
//! broadcast's details and, from `watch_info` or `play_archive`, the HLS link.

use super::common::cap;
use crate::extract::util::{html_unescape, jstr};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

const API: &str = "https://api.whowatch.tv/lives";

/// (`archives` or `viewer`, id).
fn parse(url: &str) -> Option<(String, String)> {
    let re = crate::extract::util::regex_cached(r"^https?://whowatch\.tv/(archives|viewer)/(\d+)").ok()?;
    let c = re.captures(url)?;
    Some((c[1].to_string(), c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    parse(url).is_some()
}

fn clean(s: Option<String>) -> Option<String> {
    s.map(|t| html_unescape(t.trim())).filter(|t| !t.is_empty())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (kind, id) = parse(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, info) = http.get_json_status(&format!("{API}/{id}"), &[]).await?;
    if let Some(code) = jstr(&info, &["error_code"]).filter(|c| !c.is_empty()) {
        let msg = clean(jstr(&info, &["error_message"])).map(|m| format!("{code}: {m}")).unwrap_or(code);
        return Err(ExtractError::unavailable(format!("WhoWatch: {msg}")));
    }
    let live = &info["live"];
    let status = jstr(live, &["live_status"]).unwrap_or_default();
    let user_path = jstr(live, &["user", "user_path"]);
    let (stream, view_count, duration) = if kind == "archives" {
        if status == "DELETED" {
            return Err(ExtractError::unavailable("WhoWatch: this video is no longer available"));
        }
        let s = http.get_json(&format!("{API}/{id}/play_archive"), &[]).await?;
        (s, info["archive_play_count"].as_u64(), live["running_time"].as_f64())
    } else {
        if status != "PUBLISHING" {
            return Err(ExtractError::unavailable(format!("WhoWatch: {} is not live right now", user_path.clone().unwrap_or_else(|| id.clone()))));
        }
        let s = http.get_json(&format!("{API}/{id}/watch_info?hls=true"), &[]).await?;
        (s, live["total_view_count"].as_u64(), None)
    };
    let hls = jstr(&stream, &["hls_url"]).filter(|u| u.starts_with("http")).ok_or_else(|| ExtractError::unavailable("WhoWatch: no stream link"))?;
    let mut f = Format::hls("hls", &hls);
    // The link names its rendition (`.../352p15-.../playlist.m3u8`).
    if let Some(h) = cap(r"/(\d{3,4})p(\d+)?-", &hls, "") {
        f.height = h.parse().ok();
        f.fps = cap(r"/\d{3,4}p(\d+)-", &hls, "").and_then(|x| x.parse().ok());
    }
    let ts = live["started_at"].as_i64().map(|t| t / 1000);
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: clean(jstr(live, &["title"])).unwrap_or_else(|| id.clone()),
        extractor: "whowatch".into(),
        webpage_url: url.to_string(),
        description: clean(jstr(live, &["telop"])),
        uploader: clean(jstr(live, &["user", "name"])),
        uploader_id: jstr(live, &["user", "account_name"]).filter(|a| !a.is_empty()),
        thumbnail: jstr(live, &["latest_thumbnail_url"]),
        like_count: live["nice_info"]["total_count"].as_u64(),
        view_count,
        duration,
        timestamp: ts,
        upload_date: ts.map(crate::extract::util::date_from_unix),
        tags: clean(jstr(live, &["category", "name"])).into_iter().collect(),
        is_live: (kind == "viewer").then_some(true),
        formats: vec![f],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn urls() {
        assert_eq!(super::parse("https://whowatch.tv/viewer/74386035"), Some(("viewer".into(), "74386035".into())));
        assert_eq!(super::parse("https://whowatch.tv/archives/73287032"), Some(("archives".into(), "73287032".into())));
        assert!(!super::matches("https://whowatch.tv/profile/w:x"));
    }
}
