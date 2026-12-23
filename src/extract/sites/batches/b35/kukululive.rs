//! KukuluLive (`live.erinn.biz/live.php?h<id>`): a live stream or its time-shift recording. A recording's parts come
//! from the player's `getStreamAddr` answer (`live.player.php`; the older `live.timeshift.fplayer.php` page as
//! yt-dlp reads it is tried too); a live stream's HLS addresses from `live.player.fplayer.php` (high, low, and an
//! H.264 alternative to HEVC).

use super::common::{clean_html, element_by_id, get_text_status, js_object_after, re};
use crate::extract::util::{date_from_unix, html_unescape, jnum, jstr, meta, url_join};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;
use std::sync::OnceLock;

const BASE: &str = "https://live.erinn.biz";

fn stream_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://live\.erinn\.biz/live\.php\?h(\d+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    stream_id(url).is_some()
}

/// The `key=value&...` answer of the live quality endpoint as (key, first value) pairs.
fn parse_qs(s: &str) -> Vec<(String, String)> {
    url::form_urlencoded::parse(s.trim().as_bytes()).map(|(k, v)| (k.into_owned(), v.into_owned())).collect()
}

fn quality_formats(qs: &[(String, String)], out: &mut Vec<Format>) {
    let get = |k: &str| qs.iter().find(|(kk, _)| kk == k).map(|(_, v)| v.clone()).filter(|v| !v.is_empty());
    let quality = get("now_quality").unwrap_or_else(|| "hls".into());
    let pref = match quality.as_str() {
        "low" => 0,
        "h264" => 1,
        "high" => 2,
        _ => -1,
    };
    if let Some(u) = get("hlsaddr").filter(|u| u.starts_with("http")) {
        let mut f = Format::hls(&quality, &u);
        f.vcodec = get("vcodec");
        f.preference = Some(pref);
        out.push(f);
    }
    if let Some(u) = get("hlsaddr_audioonly").filter(|u| u.starts_with("http")) {
        let mut f = super::common::hls_audio(&format!("{quality}-audioonly"), &u, "aac");
        f.preference = Some(pref);
        out.push(f);
    }
}

async fn live(http: &Http, id: &str, title: String, description: Option<String>, url: &str) -> Result<Extracted> {
    let mut formats = Vec::new();
    for (desc, code) in [("high", "Z"), ("low", "ForceLow")] {
        let mut force = vec![None];
        let mut i = 0;
        while i < force.len() {
            let mut q = format!("{BASE}/live.player.fplayer.php?hash={id}&action=get{code}liveByAjax");
            if let Some(f) = force[i] {
                q.push_str(&format!("&force_h264={f}"));
            }
            let (status, _, body) = get_text_status(http, &q, &[("Referer", url)]).await?;
            if status >= 400 {
                break;
            }
            let qs = parse_qs(&body);
            quality_formats(&qs, &mut formats);
            if desc == "high" && force[i].is_none() && qs.iter().any(|(k, v)| k == "vcodec" && v == "HEVC") {
                force.push(Some("1"));
            }
            i += 1;
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("KukuluLive: no stream address for this live broadcast"));
    }
    Ok(Extracted::Video(Media {
        id: id.into(),
        title,
        extractor: "KukuluLive".into(),
        webpage_url: url.into(),
        description,
        is_live: Some(true),
        formats,
        ..Default::default()
    }))
}

/// The recording's parts: (HLS link, start time).
async fn timeshift_sources(http: &Http, id: &str, url: &str) -> Result<Vec<(String, Option<i64>)>> {
    let read = |srcs: &Value| -> Vec<(String, Option<i64>)> {
        srcs.as_array()
            .into_iter()
            .flatten()
            .filter_map(|s| Some((url_join(BASE, &jstr(s, &["file"])?), jnum(s, &["time_start"]).map(|t| t as i64))))
            .collect()
    };
    let (status, _, body) = get_text_status(http, &format!("{BASE}/live.player.php?hash={id}&force_h264=1&action=getStreamAddr"), &[("Referer", url)]).await?;
    if status < 400 {
        if let Ok(v) = serde_json::from_str::<Value>(&body) {
            if v["result"] == "OK" {
                return Ok(read(&v["fplayer_source"]));
            }
            if let Some(msg) = jstr(&v, &["msg"]) {
                return Err(ExtractError::unavailable(format!("KukuluLive: {msg}")));
            }
        }
    }
    let (status, _, page) = get_text_status(http, &format!("{BASE}/live.timeshift.fplayer.php?hash={id}"), &[("Referer", url)]).await?;
    if status >= 400 {
        return Err(ExtractError::unavailable("KukuluLive: no recording for this broadcast"));
    }
    Ok(read(&js_object_after(&page, r"var\s+fplayer_source\s*=").unwrap_or(Value::Null)))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = stream_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http.get_text(url, &[]).await?;
    if page.contains(">タイムシフトが見つかりませんでした。<") {
        return Err(ExtractError::unavailable("KukuluLive: this stream has expired"));
    }
    let title = element_by_id(&page.replace("<SPAN", "<span").replace("SPAN>", "span>"), "livetitle")
        .map(|t| clean_html(&t))
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| id.clone());
    let description = meta(&page, &["Description", "description"]).map(|d| html_unescape(&d));
    static LIVE: OnceLock<regex::Regex> = OnceLock::new();
    if re(&LIVE, r"var\s+timeshift\s*=\s*false").is_match(&page) {
        return live(http, &id, title, description, url).await;
    }
    let sources = timeshift_sources(http, &id, url).await?;
    if sources.is_empty() {
        return Err(ExtractError::unavailable("KukuluLive: this recording has no parts"));
    }
    let media = |i: usize, (link, ts): &(String, Option<i64>), many: bool| Media {
        id: if many { format!("{id}_{i}") } else { id.clone() },
        title: if many { format!("{title} (Part {i})") } else { title.clone() },
        extractor: "KukuluLive".into(),
        webpage_url: url.into(),
        description: description.clone(),
        timestamp: *ts,
        upload_date: ts.map(date_from_unix),
        formats: vec![Format::hls("hls", link)],
        ..Default::default()
    };
    let (_, part) = super::common::split_item(url);
    if sources.len() == 1 || part.is_some() {
        let n: usize = part.and_then(|p| p.parse().ok()).unwrap_or(1);
        let s = sources.get(n.saturating_sub(1)).ok_or_else(|| ExtractError::unavailable("KukuluLive: no such part"))?;
        return Ok(Extracted::Video(media(n, s, sources.len() > 1)));
    }
    Ok(Extracted::Playlist(Playlist {
        id: id.clone(),
        title: title.clone(),
        extractor: "KukuluLive".into(),
        webpage_url: url.into(),
        uploader: None,
        entries: (1..=sources.len())
            .map(|i| Entry {
                url: super::common::item_link(url, &i.to_string()),
                id: Some(format!("{id}_{i}")),
                title: Some(format!("{title} (Part {i})")),
                ..Default::default()
            })
            .collect(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_qualities() {
        assert_eq!(stream_id("https://live.erinn.biz/live.php?h675134569").as_deref(), Some("675134569"));
        assert!(!matches("https://live.erinn.biz/live.php"));
        let mut f = Vec::new();
        quality_formats(&parse_qs("now_quality=high&vcodec=HEVC&hlsaddr=https%3A%2F%2Fh%2Fa.m3u8&hlsaddr_audioonly=https%3A%2F%2Fh%2Fb.m3u8"), &mut f);
        assert_eq!(f.len(), 2);
        assert_eq!((f[0].format_id.as_str(), f[0].url.as_str(), f[0].vcodec.as_deref()), ("high", "https://h/a.m3u8", Some("HEVC")));
        assert_eq!(f[1].format_id, "high-audioonly");
    }
}
