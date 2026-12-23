//! Mango TV (芒果TV, `mgtv.com/b/<series>/<n>.html`, `/v/...`, `/s/<n>.html`): the web player's `tk2` token (a reversed
//! URL-safe base64 of a made-up device id and the time, as the player builds it in the open), the player API's `pm2`,
//! then the source API's streams, each resolved to an HLS playlist. VIP-only renditions have no link and are left
//! out; a video with none answers LOGIN_REQUIRED, one refused outside China GEO_BLOCKED.

use super::common::{base64_encode, cap, now_secs, uuid4};
use crate::extract::util::{enc, jnum, jstr, url_join};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle};
use std::collections::BTreeMap;

fn video_id(url: &str) -> Option<String> {
    cap(r"^https?://(?:w(?:ww)?\.)?mgtv\.com/[bsv]/(?:[^/?#]+/)*(\d+)\.html", url, "")
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// The player's `tk2`: `did=<uuid>|pno=1030|ver=0.3.0301|clit=<time>`, URL-safe base64, reversed.
fn tk2(did: &str, now: i64) -> String {
    base64_encode(format!("did={did}|pno=1030|ver=0.3.0301|clit={now}").as_bytes(), true).chars().rev().collect()
}

/// Width and height of a stream name (`720P`, `1080P SDR`, or the old 标清/高清/超清/蓝光 names).
fn resolution(name: &str, wide: bool) -> (Option<u32>, Option<u32>) {
    let h = match name {
        "标清" => Some(480),
        "高清" => Some(540),
        "超清" => Some(720),
        "蓝光" => Some(1080),
        _ => cap(r"(?i)(\d{3,4})P", name, "").and_then(|h| h.parse().ok()),
    };
    match h {
        Some(h) if wide => (Some(h * 16 / 9 + (h * 16 / 9) % 2), Some(h)),
        Some(h) => (None, Some(h)),
        None => (None, None),
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let tk = tk2(&uuid4(), now_secs());
    let api = format!("https://pcweb.api.mgtv.com/player/video?tk2={}&video_id={id}&type=pch5", enc(&tk));
    let (status, r) = http.get_json_status(&api, &[]).await?;
    if status == 401 || r["data"]["atc"].is_null() {
        let code = jnum(&r, &["code"]).map(|c| c as i64);
        let msg = jstr(&r, &["msg"]).unwrap_or_else(|| format!("answered {status}"));
        return Err(match code {
            Some(40005) => ExtractError::new("GEO_BLOCKED", format!("Mango TV: {msg} (this video plays only in China)")),
            _ => ExtractError::unavailable(format!("Mango TV: {msg}")),
        });
    }
    let data = &r["data"];
    let pm2 = jstr(data, &["atc", "pm2"]).ok_or_else(|| ExtractError::parse("Mango TV: no pm2 token"))?;
    let abroad = super::common::cookie(http, "https://www.mgtv.com/", "abroad").unwrap_or_else(|| "10".into());
    let src = format!(
        "https://tinker.glb.mgtv.com/player/getSource?_support=10000000&tk2={}&pm2={}&video_id={id}&type=pch5&auth_mode=1&cxid=&supportMse=1&src=intelmgtv&abroad={}&allowedRC=1",
        enc(&tk),
        enc(&pm2),
        enc(&abroad)
    );
    let s = http.get_json(&src, &[]).await?;
    let sd = &s["data"];
    let domain = sd["stream_domain"].as_array().into_iter().flatten().filter_map(|d| d.as_str()).find(|d| d.starts_with("http")).map(str::to_string);
    let Some(domain) = domain else {
        let msg = jstr(&s, &["msg"]).unwrap_or_default();
        return Err(ExtractError::unavailable(format!("Mango TV gave no stream server {msg}").trim().to_string()));
    };
    let mut formats = Vec::new();
    let mut vip_only = false;
    for (i, st) in sd["stream"].as_array().into_iter().flatten().enumerate() {
        let Some(path) = jstr(st, &["url"]).filter(|u| !u.is_empty()) else {
            vip_only |= jstr(st, &["vip"]).as_deref() == Some("1");
            continue;
        };
        let Ok(info) = http.get_json(&url_join(&domain, &path), &[]).await else { continue };
        let Some(m3u8) = jstr(&info, &["info"]).filter(|u| u.starts_with("http")) else { continue };
        let name = jstr(st, &["name"]).or_else(|| jstr(st, &["standardName"])).or_else(|| jstr(st, &["barName"])).unwrap_or_default();
        let tbr: Option<f64> = jstr(st, &["filebitrate"])
            .and_then(|b| b.parse().ok())
            .or_else(|| cap(r"_(\d+)_mp4/", &m3u8, "").and_then(|b| b.parse().ok()));
        let mut f = Format::hls(&tbr.map(|t| t.to_string()).unwrap_or_else(|| i.to_string()), &m3u8);
        // Each stream is one media playlist: kept as described here rather than probed into an unnamed variant.
        f.variant_id = Some(crate::http_dl::stream::plan::SINGLE_VARIANT_ID.to_string());
        f.tbr = tbr;
        f.vcodec = jstr(st, &["videoFormat"]);
        f.acodec = jstr(st, &["audioFormat"]);
        (f.width, f.height) = resolution(&name, jstr(st, &["scale"]).as_deref() == Some("16:9"));
        f.format_note = Some(name).filter(|n| !n.is_empty());
        f = f.header("Referer", url);
        formats.push(f);
    }
    if formats.is_empty() {
        return Err(if vip_only {
            ExtractError::login("Mango TV: this video is for VIP members only (pass --cookies from a signed-in session)")
        } else {
            ExtractError::unavailable("Mango TV gave no playable stream")
        });
    }
    // Subtitles: one JSON per language, each naming its SRT file.
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    if let Ok(t) = http.get_json(&format!("https://pcweb.api.mgtv.com/video/title?videoId={id}"), &[]).await {
        for sub in t["data"]["title"].as_array().into_iter().flatten() {
            let Some(path) = jstr(sub, &["url"]) else { continue };
            let lang = jstr(sub, &["captionSimpleName"]).unwrap_or_else(|| "en".into()).to_lowercase();
            if let Ok(si) = http.get_json(&format!("{domain}{path}"), &[]).await {
                if let Some(u) = jstr(&si, &["info"]).filter(|u| u.starts_with("http")) {
                    subtitles.entry(lang).or_default().push(Subtitle { url: u, ext: "srt".into(), name: jstr(sub, &["name"]) });
                }
            }
        }
    }
    let info = &data["info"];
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(info, &["title"]).map(|t| t.trim().to_string()).unwrap_or_else(|| id.clone()),
        extractor: "MangoTV".into(),
        webpage_url: url.to_string(),
        description: jstr(info, &["desc"]),
        duration: jnum(info, &["duration"]).or_else(|| jstr(info, &["duration"]).and_then(|d| d.parse().ok())),
        thumbnail: jstr(info, &["thumb"]).filter(|u| u.starts_with("http")),
        formats,
        subtitles,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_token() {
        assert_eq!(video_id("http://www.mgtv.com/v/1/290525/f/3116640.html").as_deref(), Some("3116640"));
        assert_eq!(video_id("https://w.mgtv.com/b/427837/15588271.html").as_deref(), Some("15588271"));
        assert_eq!(video_id("https://www.mgtv.com/s/3186780.html").as_deref(), Some("3186780"));
        assert_eq!(video_id("https://w.mgtv.com/b/388252/15634192.html?fpa=33318&fpos=4&lastp=ch_home").as_deref(), Some("15634192"));
        assert!(video_id("https://www.mgtv.com/").is_none());
        // Python: base64.urlsafe_b64encode(b'did=x|pno=1030|ver=0.3.0301|clit=1700000000')[::-1]
        assert_eq!(tk2("x", 1_700_000_000), "==AMwADMwADMwcTM9QXasNGfxAzMw4yMuATPyVmd8BzMwETPv5Gc8hXPklGZ");
        assert_eq!(resolution("720P", true), (Some(1280), Some(720)));
        assert_eq!(resolution("1080P SDR", true), (Some(1920), Some(1080)));
        assert_eq!(resolution("高清", false), (None, Some(540)));
    }
}
