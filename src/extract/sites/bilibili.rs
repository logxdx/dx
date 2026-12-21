//! Bilibili videos (`bilibili.com/video/BV...`, `/video/av<n>`, `b23.tv` short links): the page's `__playinfo__` (or
//! the playurl API when the page lacks it) gives separate DASH video and audio files, joined after the download.
//! Without a signed-in session (`--cookies`) Bilibili serves up to 480p or 720p.

use crate::extract::util::{date_from_unix, host, jnum, jstr, json_after, path_parts, query_param};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;

const REFERER: &str = "https://www.bilibili.com/";

pub fn matches(url: &str) -> bool {
    let h = host(url);
    if h == "b23.tv" {
        return true;
    }
    let p = path_parts(url);
    h == "bilibili.com" && p.first().map(String::as_str) == Some("video") && p.get(1).is_some_and(|id| id.starts_with("BV") || id.starts_with("av"))
}

fn dash_formats(data: &Value) -> Vec<Format> {
    let dash = &data["dash"];
    let notes: std::collections::HashMap<u64, String> = data["accept_quality"]
        .as_array()
        .into_iter()
        .flatten()
        .zip(data["accept_description"].as_array().into_iter().flatten())
        .filter_map(|(q, d)| Some((q.as_u64()?, d.as_str()?.to_string())))
        .collect();
    let link = |s: &Value| jstr(s, &["baseUrl"]).or_else(|| jstr(s, &["base_url"]));
    let mut out = Vec::new();
    for v in dash["video"].as_array().into_iter().flatten() {
        let Some(u) = link(v) else { continue };
        let qn = jnum(v, &["id"]).unwrap_or(0.0) as u64;
        let codecs = jstr(v, &["codecs"]).unwrap_or_default();
        let mut f = Format::http(&format!("{qn}-{}", codecs.split('.').next().unwrap_or("v")), &u, "mp4").header("Referer", REFERER);
        f.vcodec = Some(codecs);
        f.acodec = Some("none".into());
        f.width = jnum(v, &["width"]).map(|x| x as u32);
        f.height = jnum(v, &["height"]).map(|x| x as u32);
        f.fps = jstr(v, &["frameRate"]).or_else(|| jstr(v, &["frame_rate"])).and_then(|r| r.parse().ok());
        f.tbr = jnum(v, &["bandwidth"]).map(|b| b / 1000.0);
        f.format_note = notes.get(&qn).cloned();
        out.push(f);
    }
    let audio = dash["audio"].as_array().into_iter().flatten().chain(dash["dolby"]["audio"].as_array().into_iter().flatten());
    for a in audio.chain(std::iter::once(&dash["flac"]["audio"]).filter(|a| a.is_object())) {
        let Some(u) = link(a) else { continue };
        let codecs = jstr(a, &["codecs"]).unwrap_or_else(|| "mp4a.40.2".into());
        let ext = if codecs.starts_with("fLaC") || codecs.starts_with("flac") { "flac" } else { "m4a" };
        let mut f = Format::http(&format!("{}", jnum(a, &["id"]).unwrap_or(0.0) as u64), &u, ext).header("Referer", REFERER).audio_only(&codecs);
        f.abr = jnum(a, &["bandwidth"]).map(|b| b / 1000.0);
        f.tbr = f.abr;
        out.push(f);
    }
    // Old videos without DASH: one FLV/MP4 file.
    if out.is_empty() {
        if let [one] = data["durl"].as_array().map(Vec::as_slice).unwrap_or(&[]) {
            if let Some(u) = jstr(one, &["url"]) {
                let ext = if u.contains(".flv") { "flv" } else { "mp4" };
                let mut f = Format::http("durl", &u, ext).header("Referer", REFERER);
                f.filesize = jnum(one, &["size"]).map(|x| x as u64);
                out.push(f);
            }
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (page_url, html) = http.get_text(url, &[("Referer", REFERER)]).await?;
    if !matches!(host(&page_url).as_str(), "bilibili.com") {
        return Err(ExtractError::unsupported(url));
    }
    let state = json_after(&html, "window.__INITIAL_STATE__=").or_else(|| json_after(&html, "__INITIAL_STATE__"));
    let vd = state.as_ref().map(|s| s["videoData"].clone()).unwrap_or(Value::Null);
    let bvid = jstr(&vd, &["bvid"]).or_else(|| path_parts(&page_url).get(1).cloned()).unwrap_or_default();
    let pages: Vec<Value> = vd["pages"].as_array().cloned().unwrap_or_default();
    let part = query_param(&page_url, "p").and_then(|p| p.parse::<usize>().ok());

    // A video of several parts, linked without `?p=`: a playlist of its parts.
    if pages.len() > 1 && part.is_none() {
        return Ok(Extracted::Playlist(Playlist {
            id: bvid.clone(),
            title: jstr(&vd, &["title"]).unwrap_or_else(|| bvid.clone()),
            extractor: "bilibili".into(),
            webpage_url: format!("https://www.bilibili.com/video/{bvid}"),
            uploader: jstr(&vd, &["owner", "name"]),
            entries: pages
                .iter()
                .enumerate()
                .map(|(i, p)| Entry {
                    url: format!("https://www.bilibili.com/video/{bvid}?p={}", i + 1),
                    id: Some(format!("{bvid}_p{}", i + 1)),
                    title: jstr(p, &["part"]),
                    duration: jnum(p, &["duration"]),
                    uploader: None,
                })
                .collect(),
        }));
    }
    let page = part.and_then(|p| pages.get(p.saturating_sub(1)).cloned());
    let in_page = json_after(&html, "window.__playinfo__=").or_else(|| json_after(&html, "__playinfo__"));
    let data = match (&page, in_page) {
        (None, Some(pi)) if pi["data"].is_object() => pi["data"].clone(),
        _ => {
            let cid = page.as_ref().and_then(|p| jstr(p, &["cid"])).or_else(|| jstr(&vd, &["cid"]))
                .ok_or_else(|| ExtractError::parse("Bilibili page without video data"))?;
            let api = format!("https://api.bilibili.com/x/player/playurl?bvid={bvid}&cid={cid}&fnval=4048&fourk=1&qn=127");
            let r = http.get_json(&api, &[("Referer", REFERER)]).await?;
            if r["code"].as_i64().unwrap_or(0) != 0 {
                return Err(ExtractError::unavailable(format!("Bilibili: {}", jstr(&r, &["message"]).unwrap_or_default())));
            }
            r["data"].clone()
        }
    };
    let formats = dash_formats(&data);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Bilibili returned no streams (region-locked, paid, or needs --cookies)"));
    }
    let ts = jnum(&vd, &["pubdate"]).map(|t| t as i64);
    let mut title = jstr(&vd, &["title"]).unwrap_or_else(|| bvid.clone());
    if let (Some(p), Some(n)) = (&page, part) {
        if pages.len() > 1 {
            title = format!("{title} p{n:02} {}", jstr(p, &["part"]).unwrap_or_default());
        }
    }
    Ok(Extracted::Video(Media {
        id: match part {
            Some(n) if pages.len() > 1 => format!("{bvid}_p{n}"),
            _ => bvid.clone(),
        },
        title,
        extractor: "bilibili".into(),
        webpage_url: page_url,
        uploader: jstr(&vd, &["owner", "name"]),
        uploader_id: jstr(&vd, &["owner", "mid"]),
        duration: page.as_ref().and_then(|p| jnum(p, &["duration"])).or_else(|| jnum(&vd, &["duration"])).or_else(|| jnum(&data, &["timelength"]).map(|ms| ms / 1000.0)),
        description: jstr(&vd, &["desc"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        view_count: jnum(&vd, &["stat", "view"]).map(|x| x as u64),
        like_count: jnum(&vd, &["stat", "like"]).map(|x| x as u64),
        thumbnail: jstr(&vd, &["pic"]).map(|u| crate::extract::util::abs_url(&u)),
        formats,
        http_headers: [("Referer".to_string(), REFERER.to_string())].into(),
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn links() {
        assert!(super::matches("https://www.bilibili.com/video/BV13x41117TL"));
        assert!(super::matches("http://www.bilibili.com/video/av1074402/"));
        assert!(super::matches("https://b23.tv/abc"));
        assert!(!super::matches("https://www.bilibili.com/anime"));
    }
}
