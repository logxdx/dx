//! Team Coco (`teamcoco.com/<path>`, any page with a video): the Next.js page data's `video-player` block lists the
//! HLS master and MP4 renditions, its `meta-tags` and `video-info` blocks the title and description. The video id is
//! the poster's `?id=`.

use super::common::{clean_html, next_data, page};
use crate::extract::util::{host, jstr, query_param, url_join};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::{Map, Value};

pub fn matches(url: &str) -> bool {
    matches!(host(url).as_str(), "teamcoco.com" | "www.teamcoco.com")
        && url.split_once("teamcoco.com/").is_some_and(|(_, p)| !p.is_empty() && !p.starts_with(['?', '#']))
}

/// The props of the `meta-tags`, `video-player` and `video-info` blocks, merged (the first value of a key wins).
fn merged_props(page_data: &Value) -> Map<String, Value> {
    let mut out = Map::new();
    for b in page_data["blocks"].as_array().into_iter().flatten() {
        if !matches!(b["name"].as_str(), Some("meta-tags" | "video-player" | "video-info")) {
            continue;
        }
        for (k, v) in b["props"].as_object().into_iter().flatten() {
            if !v.is_null() && !out.contains_key(k) {
                out.insert(k.clone(), v.clone());
            }
        }
    }
    out
}

/// (width, height) of a named MP4 rendition.
fn quality(label: &str) -> Option<(u32, u32)> {
    Some(match label {
        "low" => (480, 272),
        "sd" => (640, 360),
        "hd" => (1280, 720),
        "uhd" => (1920, 1080),
        _ => return None,
    })
}

fn formats(info: &Map<String, Value>) -> Vec<Format> {
    let mut out = Vec::new();
    for s in info.get("src").and_then(Value::as_array).into_iter().flatten() {
        let (Some(label), Some(mut u)) = (jstr(s, &["label"]), jstr(s, &["src"])) else { continue };
        if u.starts_with("https:/") && !u.starts_with("https://") {
            u = u.replacen(":/", "://", 1);
        }
        let ty = jstr(s, &["type"]).unwrap_or_default();
        if label == "hls" || u.contains(".m3u8") || ty.contains("mpegurl") {
            out.push(Format::hls(&label, &u));
        } else if let Some((w, h)) = quality(&label) {
            if u.starts_with("/mp4:protected/") {
                continue;
            }
            let mut f = Format::http(&label, &u, "mp4");
            f.width = Some(w);
            f.height = Some(h);
            out.push(f);
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if !matches(url) {
        return Err(ExtractError::unsupported(url));
    }
    let (page_url, html) = page(http, url, "Team Coco").await?;
    let data = next_data(&html).ok_or_else(|| ExtractError::parse("Team Coco: no page data"))?;
    let info = merged_props(&data["props"]["pageProps"]["pageData"]);
    let formats = formats(&info);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Team Coco: no video on this page"));
    }
    let thumb = ["image", "poster"].iter().find_map(|k| info.get(*k).and_then(Value::as_str)).map(|t| url_join("https://teamcoco.com/", t));
    let display_id = url.split_once("teamcoco.com/").map(|(_, p)| p.split(['?', '#']).next().unwrap_or(p).trim_end_matches('/').replace('/', "_")).unwrap_or_default();
    let id = thumb.as_deref().and_then(|t| query_param(t, "id")).unwrap_or_else(|| display_id.clone());
    Ok(Extracted::Video(Media {
        title: info.get("title").and_then(Value::as_str).map(str::to_string).unwrap_or(display_id),
        id,
        extractor: "Teamcoco".into(),
        webpage_url: page_url,
        description: info.get("description").or(info.get("descriptionHtml")).and_then(Value::as_str).map(clean_html).filter(|d| !d.is_empty()),
        thumbnail: thumb,
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links_and_blocks() {
        assert!(matches("http://teamcoco.com/video/mary-kay-remote"));
        assert!(matches("http://teamcoco.com/italy/conan-jordan-schlansky-hit-the-streets-of-florence"));
        assert!(!matches("https://teamcoco.com/"));
        assert!(!matches("https://conanclassic.com/video/x"));
        let pd = json!({"blocks":[
            {"name":"meta-tags","props":{"title":"T","image":"/image/thumb?id=80187"}},
            {"name":"video-player","props":{"src":[{"label":"hls","src":"https://c/m.m3u8"},{"label":"hd","src":"https:/c/a.mp4"}],"poster":"/p"}},
            {"name":"grid","props":{"title":"More"}}]});
        let info = merged_props(&pd);
        assert_eq!(info["title"], "T");
        let f = formats(&info);
        assert_eq!(f.len(), 2);
        assert_eq!(f[1].url, "https://c/a.mp4");
        assert_eq!(f[1].height, Some(720));
    }
}
