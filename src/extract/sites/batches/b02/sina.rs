//! Sina Video (`video.sina.com.cn/view/<id>.html`, pages with `#<id>`, article pages that carry a `video_id`, and the
//! old `outplay.php/<token>.swf` embeds): the web player's `public/video/play` API, which hands out signed MP4 (and
//! FLV) links.

use crate::extract::util::{host, jnum, jstr, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use regex::Regex;
use std::sync::OnceLock;

#[derive(Debug, PartialEq)]
enum Page {
    /// The numeric video id.
    Id(String),
    /// A page whose source names the video id.
    Page,
    /// An old Flash embed that redirects to the video's page.
    Token,
}

fn page(url: &str) -> Option<Page> {
    if !url.starts_with("http") {
        return None;
    }
    let h = host(url);
    if !(h == "video.sina.com.cn" || h.ends_with(".video.sina.com.cn")) {
        return None;
    }
    let digits = |s: &str| (!s.is_empty() && s.chars().all(|c| c.is_ascii_digit())).then(|| s.to_string());
    let p = path_parts(url);
    if let Some(frag) = url.split_once('#').map(|(_, f)| f) {
        let id: String = frag.chars().take_while(char::is_ascii_digit).collect();
        if !id.is_empty() {
            return Some(Page::Id(id));
        }
    }
    if p.first().map(String::as_str) == Some("view") {
        if let Some(id) = p.get(1).and_then(|f| digits(f.split('.').next().unwrap_or(f))) {
            return Some(Page::Id(id));
        }
    }
    if p.len() >= 4 && p[0] == "api" && p[1] == "sinawebApi" && p[2] == "outplay.php" {
        return Some(Page::Token);
    }
    if p.len() >= 2 && p.last().is_some_and(|l| l.ends_with(".html") || l.ends_with(".shtml")) {
        return Some(Page::Page);
    }
    None
}

pub fn matches(url: &str) -> bool {
    page(url).is_some()
}

fn ext_of(kind: &str) -> Option<&'static str> {
    match kind {
        "mp4" => Some("mp4"),
        "hlv" | "flv" => Some("flv"),
        _ => None,
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let mut url = url.to_string();
    let id = loop {
        match page(&url).ok_or_else(|| ExtractError::unsupported(&url))? {
            Page::Id(id) => break id,
            Page::Token => {
                let (to, _, _) = http.probe(&url, &[]).await?;
                if to == url || page(&to).is_none_or(|p| p == Page::Token) {
                    return Err(ExtractError::unavailable("Sina: this embed no longer leads to a video"));
                }
                url = to;
            }
            Page::Page => {
                let (_, html) = http.get_text(&url, &[]).await?;
                static ID: OnceLock<Regex> = OnceLock::new();
                let re = ID.get_or_init(|| Regex::new(r#"video_id\s*:\s*['"]?(\d+)"#).unwrap());
                break re.captures(&html).map(|c| c[1].to_string()).ok_or_else(|| {
                    ExtractError::unavailable("Sina: this page has no video (deleted, or not a video page)")
                })?;
            }
        }
    };
    let api = format!(
        "http://api.ivideo.sina.com.cn/public/video/play?video_id={id}&appver=V11220.191231.02&appname=sinaplayer_pc&applt=web&tags=sinaplayer_pc&player=all&plid=2019090301"
    );
    let r = http.get_json(&api, &[("Referer", "http://video.sina.com.cn/")]).await?;
    if r["code"].as_i64() != Some(1) {
        return Err(ExtractError::unavailable(format!(
            "Sina: {}",
            jstr(&r, &["errorMessage"]).or_else(|| jstr(&r, &["Message"])).unwrap_or_else(|| "video not found".into())
        )));
    }
    let d = &r["data"];
    if d["is_drm"].as_i64().unwrap_or(0) != 0 || jstr(d, &["is_drm"]).is_some_and(|s| s != "0") {
        return Err(ExtractError::drm("Sina"));
    }
    let formats = formats_from(d);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Sina returned no playable files for this video"));
    }
    let ts = jnum(d, &["create_time"]).or_else(|| jstr(d, &["create_time"]).and_then(|s| s.parse().ok())).map(|t| t as i64);
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(d, &["title"]).unwrap_or_else(|| id.clone()),
        extractor: "sina".into(),
        webpage_url: jstr(d, &["video_url"]).unwrap_or_else(|| format!("http://video.sina.com.cn/view/{id}.html")),
        description: jstr(d, &["description"]).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
        thumbnail: jstr(d, &["image"]),
        // `length` is in milliseconds.
        duration: jstr(d, &["length"]).and_then(|s| s.parse::<f64>().ok()).map(|ms| ms / 1000.0),
        timestamp: ts,
        upload_date: ts.map(crate::extract::util::date_from_unix),
        formats,
        ..Default::default()
    }))
}

fn formats_from(d: &serde_json::Value) -> Vec<Format> {
    let num = |v: &serde_json::Value, k: &str| jnum(v, &[k]).or_else(|| jstr(v, &[k]).and_then(|s| s.parse().ok()));
    let order = ["cif", "sd", "hd", "fhd", "ffd"];
    d["videos"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| {
            let ext = ext_of(&jstr(v, &["type"])?)?;
            let u = jstr(v, &["dispatch_result", "url"])?;
            let def = jstr(v, &["definition"]).unwrap_or_default();
            let mut f = Format::http(&format!("{def}-{ext}"), &u, ext);
            f.width = num(v, "width").map(|x| x as u32);
            f.height = num(v, "height").map(|x| x as u32);
            f.filesize = num(v, "size").map(|x| x as u64);
            f.vcodec = jstr(v, &["codec"]).filter(|c| !c.is_empty()).map(|c| c.to_ascii_lowercase());
            // MP4 before FLV at the same definition.
            let q = order.iter().position(|o| *o == def).map(|i| i as i32 * 10).unwrap_or(0);
            f.preference = Some(q + if ext == "mp4" { 1 } else { 0 });
            Some(f)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_formats() {
        assert_eq!(page("http://video.sina.com.cn/news/spj/topvideoes20160504/?opsubject_id=top1#250576622"), Some(Page::Id("250576622".into())));
        assert_eq!(page("http://video.sina.com.cn/view/250587748.html"), Some(Page::Id("250587748".into())));
        assert_eq!(page("http://video.sina.com.cn/v/b/101314253-1290078633.html"), Some(Page::Page));
        assert_eq!(page("http://video.sina.com.cn/api/sinawebApi/outplay.php/abc.swf"), Some(Page::Token));
        assert_eq!(page("http://news.video.sina.com.cn/view/1.html"), Some(Page::Id("1".into())));
        assert_eq!(page("http://video.sina.com.cn/"), None);
        assert_eq!(page("http://news.sina.com.cn/view/250587748.html"), None);
        let d = serde_json::json!({"videos": [
            {"type": "mp4", "definition": "sd", "width": "592", "height": "480", "size": "7801241", "codec": "H264",
             "dispatch_result": {"url": "http://edge.ivideo.sina.com.cn/1.mp4?x"}},
            {"type": "hlv", "definition": "sd", "dispatch_result": {"url": "http://edge.ivideo.sina.com.cn/2.hlv"}},
            {"type": "m3u8", "definition": "sd", "dispatch_result": {"url": "http://x"}}]});
        let f = formats_from(&d);
        assert_eq!(f.iter().map(|f| f.format_id.as_str()).collect::<Vec<_>>(), vec!["sd-mp4", "sd-flv"]);
        assert_eq!(f[0].height, Some(480));
        assert!(f[0].preference > f[1].preference);
    }
}
