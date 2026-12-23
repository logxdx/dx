//! Ivideon TV public cameras (`ivideon.com/tv/[.../]camera/<server id>/<camera id>`): the live FLV stream in its
//! three qualities, with the camera's name from its page.

use super::common::search_html;
use crate::extract::util::{jstr, json_after, meta, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

const QUALITIES: [&str; 3] = ["low", "mid", "hi"];

/// (server id, camera id).
fn ids(url: &str) -> Option<(String, String)> {
    let u = url::Url::parse(url).ok()?;
    if !matches!(u.scheme(), "http" | "https") || !matches!(u.host_str(), Some("ivideon.com" | "www.ivideon.com")) {
        return None;
    }
    let p = path_parts(url);
    if p.first().map(String::as_str) != Some("tv") {
        return None;
    }
    let i = p.iter().position(|s| s == "camera")?;
    let server = p.get(i + 1)?;
    let camera = p.get(i + 2)?;
    let (n, hex) = server.split_once('-')?;
    let ok = !n.is_empty()
        && n.chars().all(|c| c.is_ascii_digit())
        && !hex.is_empty()
        && hex.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        && !camera.is_empty()
        && camera.chars().all(|c| c.is_ascii_digit());
    ok.then(|| (server.clone(), camera.clone()))
}

pub fn matches(url: &str) -> bool {
    ids(url).is_some()
}

fn formats(server: &str, camera: &str) -> Vec<Format> {
    QUALITIES
        .iter()
        .enumerate()
        .map(|(q, id)| {
            let u = format!("https://streaming.ivideon.com/flv/live?server={server}&camera={camera}&sessionId=demo&q={q}");
            let mut f = Format::http(id, &u, "flv");
            f.preference = Some(q as i32);
            f
        })
        .collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (server, camera) = ids(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let page = format!("https://www.ivideon.com/tv/camera/{server}/{camera}/");
    let html = http.get_text(&page, &[]).await.map(|(_, h)| h).unwrap_or_default();
    let info = json_after(&html, "var config = ").and_then(|c| c.pointer("/ivTvAppOptions/currentCameraInfo").cloned());
    let name = info
        .as_ref()
        .and_then(|i| jstr(i, &["camera_name"]))
        .or_else(|| meta(&html, &["name"]))
        .or_else(|| search_html(&html, &[r#"<h1[^>]+class="b-video-title"[^>]*>([^<]+)"#]));
    // A camera that is offline or not public answers the stream request with a JSON refusal (418) instead of FLV.
    match http.peek(&formats(&server, &camera)[0].url, &[]).await {
        Err(e) if e.message.contains("answered 418") || e.code == "HTTP_FORBIDDEN" || e.code == "NOT_FOUND" => {
            return Err(ExtractError::unavailable("Ivideon: this camera is offline or not public"));
        }
        Ok(p) if p.body.as_deref().is_some_and(|b| b.contains("\"success\": false") || b.contains("\"success\":false")) => {
            return Err(ExtractError::unavailable("Ivideon: this camera is offline or not public"));
        }
        _ => {}
    }
    Ok(Extracted::Video(Media {
        title: name.unwrap_or_else(|| server.clone()),
        id: server.clone(),
        extractor: "ivideon".into(),
        webpage_url: page,
        description: info.as_ref().and_then(|i| jstr(i, &["misc", "description"])),
        is_live: Some(true),
        formats: formats(&server, &camera),
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        let s = "100-916ca13b5c4ad9f564266424a026386d";
        assert_eq!(ids(&format!("https://www.ivideon.com/tv/camera/{s}/0/")), Some((s.into(), "0".into())));
        assert_eq!(ids("https://www.ivideon.com/tv/camera/100-c4ee4cb9ede885cf62dfbe93d7b53783/589824/?lang=ru").map(|x| x.1).as_deref(), Some("589824"));
        assert!(ids("https://www.ivideon.com/tv/map/22.917923/-31.816406/16/camera/100-e7bc16c7d4b5bbd633fd5350b66dfa9a/0").is_some());
        assert!(ids("https://www.ivideon.com/camera/100-e7bc/0").is_none());
        assert!(formats("1-a", "0")[2].url.ends_with("&q=2"));
    }
}
