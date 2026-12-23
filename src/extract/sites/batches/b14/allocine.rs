//! AlloCiné trailers and videos (`allocine.fr/video/player_gen_cmedia=<id>...`, `/video/video-<id>/`, article and film
//! pages). The page's `data-model` names the video: its own MP4 sources (`ld`/`md`/`hd`) on older entries, otherwise the
//! Dailymotion copy AlloCiné now plays, which goes to dx's Dailymotion extractor. Pages without a model use the old
//! `AcVisiondataV5` web service, as yt-dlp does.

use crate::extract::util::{host, html_title, html_unescape, jnum, jstr, meta, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

fn page_id(url: &str) -> Option<String> {
    if host(url) != "allocine.fr" {
        return None;
    }
    let p = path_parts(url);
    let (section, rest) = (p.first()?.as_str(), p.get(1)?.as_str());
    if !matches!(section, "article" | "video" | "film") {
        return None;
    }
    let num = ["fichearticle_gen_carticle=", "player_gen_cmedia=", "fichefilm_gen_cfilm=", "video-"].iter().find_map(|pre| rest.strip_prefix(pre))?;
    let id: String = num.chars().take_while(|c| c.is_ascii_digit()).collect();
    (!id.is_empty()).then_some(id)
}

pub fn matches(url: &str) -> bool {
    page_id(url).is_some()
}

fn quality(id: &str) -> i32 {
    match id {
        "ld" => 0,
        "md" => 1,
        "hd" => 2,
        _ => -1,
    }
}

fn model(html: &str) -> Option<Value> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"data-model="([^"]+)""#).unwrap());
    re.captures_iter(html).find_map(|c| serde_json::from_str::<Value>(&html_unescape(&c[1])).ok().filter(|v| v["videos"].is_array()))
}

/// Formats from the model's `sources` (`{"ld": url, ...}`): the id and quality from the file name (`<id>_<quality>_...`).
fn source_formats(v: &Value) -> Vec<Format> {
    let mut out: Vec<Format> = v["sources"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(_, u)| {
            let u = u.as_str()?;
            let base = u.split('?').next()?.rsplit('/').next()?;
            let fid = base.split('_').nth(1).unwrap_or("http").to_string();
            let mut f = Format::http(&fid, u, "mp4");
            f.preference = Some(quality(&fid));
            Some(f)
        })
        .collect();
    out.sort_by_key(|f| f.preference);
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let display_id = page_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page_url, html) = http.get_text(url, &[]).await?;
    let thumb = meta(&html, &["og:image"]);
    let description = meta(&html, &["og:description", "description"]);
    let (id, title, formats, duration, view_count, ts) = if let Some(m) = model(&html) {
        let v = m["videos"][0].clone();
        let formats = source_formats(&v);
        if formats.is_empty() {
            if let Some(dm) = jstr(&v, &["idDailymotion"]).filter(|d| !d.is_empty()) {
                return Ok(Extracted::Url { url: format!("https://www.dailymotion.com/video/{dm}") });
            }
            return Err(ExtractError::unavailable("AlloCiné: this video has no playable source"));
        }
        let id = jstr(&v, &["id"]).or_else(|| v["id"].as_u64().map(|n| n.to_string())).unwrap_or_else(|| display_id.clone());
        // `2013-11-28 17:30:00.000000`, read as UTC as yt-dlp does.
        let ts = jstr(&v, &["added_at", "date"]).and_then(|d| crate::extract::util::unix_from_iso(&format!("{}Z", d.split('.').next().unwrap_or(&d).replace(' ', "T"))));
        (id, jstr(&v, &["title"]), formats, jnum(&v, &["duration"]), v["view_count"].as_u64(), ts)
    } else {
        let d = http.get_json(&format!("https://www.allocine.fr/ws/AcVisiondataV5.ashx?media={display_id}"), &[]).await?;
        let mut formats: Vec<Format> = d["video"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(k, v)| {
                let fid = k.strip_suffix("Path")?;
                let mut f = Format::http(fid, v.as_str().filter(|u| u.starts_with("http"))?, "mp4");
                f.preference = Some(quality(fid));
                Some(f)
            })
            .collect();
        formats.sort_by_key(|f| f.preference);
        let title = html_title(&html).map(|t| t.trim().trim_end_matches(" - AlloCiné").to_string());
        (display_id.clone(), title, formats, None, None, None)
    };
    if formats.is_empty() {
        return Err(ExtractError::unavailable("AlloCiné: no video on this page"));
    }
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: title.or_else(|| meta(&html, &["og:title"])).unwrap_or(id),
        extractor: "Allocine".into(),
        webpage_url: page_url,
        description,
        duration,
        view_count,
        timestamp: ts,
        upload_date: ts.map(crate::extract::util::date_from_unix),
        thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), width: None, height: None }).collect(),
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
    fn links_and_models() {
        assert_eq!(page_id("http://www.allocine.fr/article/fichearticle_gen_carticle=18635087.html").as_deref(), Some("18635087"));
        assert_eq!(page_id("http://www.allocine.fr/video/player_gen_cmedia=19540403&cfilm=222257.html").as_deref(), Some("19540403"));
        assert_eq!(page_id("http://www.allocine.fr/video/video-19550147/").as_deref(), Some("19550147"));
        assert_eq!(page_id("https://www.allocine.fr/film/fichefilm_gen_cfilm=222257.html").as_deref(), Some("222257"));
        assert_eq!(page_id("https://www.allocine.fr/film/"), None);
        let html = r#"<div data-model="{&quot;videos&quot;:[{&quot;id&quot;:19540403,&quot;idDailymotion&quot;:&quot;x8a48qo&quot;,&quot;title&quot;:&quot;Planes 2&quot;}]}">"#;
        assert_eq!(jstr(&model(html).unwrap(), &["videos", "0", "idDailymotion"]).as_deref(), Some("x8a48qo"));
        let v = json!({"sources":{"high":"https://v/19540403_hd_013.mp4","low":"https://v/19540403_ld_013.mp4"}});
        let f = source_formats(&v);
        assert_eq!(f.iter().map(|f| f.format_id.as_str()).collect::<Vec<_>>(), vec!["ld", "hd"]);
    }
}
