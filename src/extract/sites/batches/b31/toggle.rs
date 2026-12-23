//! meWATCH (`mewatch.sg/watch/<slug>-<id>`, `live.mewatch.sg/watch/...`) and the old Toggle links
//! (`mewatch.sg/<en|zh>/<section>/.../<media id>`, `video.toggle.sg/...`, `toggle:<media id>`).
//!
//! yt-dlp maps a meWATCH item to its Toggle media id and asks Toggle's tvinci gateway for the files; that gateway is
//! gone (404). meWATCH's own API is used instead: the item's metadata, then its `videos` list (HLS, DASH, MP4), which
//! meWATCH serves only in Singapore (code 8002, answered GEO_BLOCKED). DRM-only items answer DRM_PROTECTED. Old Toggle
//! media ids have no meWATCH equivalent to look up and answer VIDEO_UNAVAILABLE.

use crate::extract::util::{jnum, jstr, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};
use serde_json::Value;

const API: &str = "https://cdn.mewatch.sg/api";

enum Kind {
    MeWatch(String),
    Toggle(String),
}

fn kind(url: &str) -> Option<Kind> {
    if let Some(id) = url.strip_prefix("toggle:") {
        return (!id.is_empty() && id.chars().all(|c| c.is_ascii_digit())).then(|| Kind::Toggle(id.to_string()));
    }
    let u = url::Url::parse(url).ok()?;
    let h = u.host_str()?;
    let p = path_parts(url);
    let digits = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
    if matches!(h, "mewatch.sg" | "www.mewatch.sg" | "live.mewatch.sg") {
        if let [w, slug] = p.as_slice() {
            if w == "watch" {
                let decoded = url::form_urlencoded::parse(format!("s={slug}").as_bytes()).next().map(|(_, v)| v.into_owned()).unwrap_or_default();
                let (_, id) = decoded.rsplit_once('-')?;
                return digits(id).then(|| Kind::MeWatch(id.to_string()));
            }
        }
    }
    if matches!(h, "mewatch.sg" | "www.mewatch.sg" | "video.toggle.sg") {
        // `/(en|zh)/(segment/){2,}<id>`
        if p.len() >= 4 && (p[0] == "en" || p[0] == "zh") && digits(&p[p.len() - 1]) {
            return Some(Kind::Toggle(p[p.len() - 1].clone()));
        }
    }
    None
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// Formats of a meWATCH `videos` answer; the bool is whether DRM-only entries were left out.
fn video_formats(v: &Value) -> (Vec<Format>, bool) {
    let list: Vec<&Value> = match v {
        Value::Array(a) => a.iter().collect(),
        Value::Object(o) => o.get("items").or_else(|| o.get("videos")).and_then(|x| x.as_array()).map(|a| a.iter().collect()).unwrap_or_default(),
        _ => Vec::new(),
    };
    let mut out: Vec<Format> = Vec::new();
    let mut drm = false;
    for item in list {
        let Some(u) = jstr(item, &["url"]).filter(|u| u.starts_with("http")) else { continue };
        if item.get("drm").is_some_and(|d| !d.is_null() && d != &Value::Bool(false)) || u.contains("/fpshls/") {
            drm = true;
            continue;
        }
        let fmt = jstr(item, &["format"]).unwrap_or_default().to_ascii_lowercase();
        let n = out.len();
        let mut f = if fmt.contains("mpegurl") || u.contains(".m3u8") {
            Format::hls(&format!("hls-{n}"), &u)
        } else if fmt.contains("dash") || u.contains(".mpd") {
            Format::dash(&format!("dash-{n}"), &u)
        } else if fmt.contains("mp4") || u.contains(".mp4") {
            Format::http(&format!("mp4-{n}"), &u, "mp4")
        } else {
            continue;
        };
        f.width = jnum(item, &["width"]).map(|x| x as u32);
        f.height = jnum(item, &["height"]).map(|x| x as u32);
        out.push(f);
    }
    (out, drm)
}

async fn mewatch(http: &Http, id: &str, url: &str) -> Result<Extracted> {
    let item = http.get_json(&format!("{API}/items/{id}?segments=all"), &[]).await?;
    let (status, videos) = http
        .get_json_status(&format!("{API}/items/{id}/videos?delivery=stream,progressive&resolution=External&segments=all"), &[])
        .await?;
    if status >= 400 {
        let msg = jstr(&videos, &["message"]).unwrap_or_else(|| format!("answered {status}"));
        return Err(match videos["code"].as_u64() {
            Some(8002) => ExtractError::new("GEO_BLOCKED", format!("meWATCH: {msg} (meWATCH plays only in Singapore)")),
            Some(_) if status == 401 || status == 403 => ExtractError::login(format!("meWATCH: {msg}")),
            _ => ExtractError::unavailable(format!("meWATCH: {msg}")),
        });
    }
    let (formats, drm) = video_formats(&videos);
    if formats.is_empty() {
        return Err(if drm { ExtractError::drm("meWATCH") } else { ExtractError::unavailable("meWATCH: no stream for this item") });
    }
    let title = match (jstr(&item, &["contextualTitle"]), jstr(&item, &["title"])) {
        (Some(show), Some(ep)) if !show.contains(&ep) && item["type"].as_str() == Some("episode") => format!("{show} - {ep}"),
        (Some(t), _) | (None, Some(t)) => t,
        _ => id.to_string(),
    };
    let thumbs: Vec<Thumbnail> = item["images"].as_object().map(|o| o.values().filter_map(|u| u.as_str()).map(|u| Thumbnail { url: u.to_string(), width: None, height: None }).collect()).unwrap_or_default();
    Ok(Extracted::Video(Media {
        id: jstr(&item, &["customId"]).unwrap_or_else(|| id.to_string()),
        title,
        extractor: "mewatch".into(),
        webpage_url: url.to_string(),
        description: jstr(&item, &["description"]),
        duration: jnum(&item, &["duration"]),
        thumbnail: thumbs.first().map(|t| t.url.clone()),
        thumbnails: thumbs,
        formats,
        ..Default::default()
    }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::MeWatch(id) => mewatch(http, &id, url).await,
        Kind::Toggle(id) => Err(ExtractError::unavailable(format!(
            "Toggle: media {id} was served by Toggle's tvinci gateway, which is gone; open the video from mewatch.sg/watch/... instead"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert!(matches!(kind("https://www.mewatch.sg/watch/Recipe-Of-Life-E1-179371"), Some(Kind::MeWatch(i)) if i == "179371"));
        assert!(matches!(kind("https://live.mewatch.sg/watch/Recipe-Of-Life-E41-189759"), Some(Kind::MeWatch(i)) if i == "189759"));
        assert!(matches!(
            kind("https://www.mewatch.sg/watch/Little-Red-Dot-Detectives-S2-%E6%90%9C%E5%AF%86%E3%80%82%E6%89%93%E5%8D%A1%E3%80%82%E5%B0%8F%E7%BA%A2%E7%82%B9-S2-E1-176232"),
            Some(Kind::MeWatch(i)) if i == "176232"
        ));
        assert!(matches!(kind("http://www.mewatch.sg/en/series/lion-moms-tif/trailers/lion-moms-premier/343115"), Some(Kind::Toggle(i)) if i == "343115"));
        assert!(matches!(kind("http://video.toggle.sg/en/clips/seraph-sun/343331"), Some(Kind::Toggle(_))));
        assert!(matches!(kind("http://www.mewatch.sg/en/movies/dug-s-special-mission/341413"), Some(Kind::Toggle(_))));
        assert!(matches!(kind("toggle:1008625"), Some(Kind::Toggle(_))));
        assert!(!matches("https://www.mewatch.sg/en/movies/341413"));
        assert!(!matches("https://www.mewatch.sg/episode/Recipe-Of-Life-E1-179371"));
    }

    #[test]
    fn videos() {
        let v: Value = serde_json::from_str(r#"[{"url":"https://a/x.m3u8","format":"application/x-mpegURL"},{"url":"https://a/y.mpd","format":"application/dash+xml","drm":{"licenseUrl":"z"}},{"url":"https://a/z.mp4","format":"video/mp4","height":720}]"#).unwrap();
        let (f, drm) = video_formats(&v);
        assert!(drm);
        assert_eq!(f.len(), 2);
        assert_eq!(f[1].height, Some(720));
    }
}
