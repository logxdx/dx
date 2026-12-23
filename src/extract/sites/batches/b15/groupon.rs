//! Groupon deals (`groupon.com/deals/<deal>`): the deal's carousel videos (YouTube) as a list. Groupon sits behind a
//! Cloudflare challenge for non-browser clients at times; dx then answers BLOCKED.

use crate::extract::util::{host, json_after_re, meta, path_parts};
use crate::extract::{Entry, ExtractError, Extracted, Http, Playlist, Result};
use regex::Regex;
use serde_json::Value;

pub fn matches(url: &str) -> bool {
    deal_id(url).is_some()
}

fn deal_id(url: &str) -> Option<String> {
    if host(url) != "groupon.com" {
        return None;
    }
    match path_parts(url).as_slice() {
        [d, id, ..] if d == "deals" && !id.is_empty() => Some(id.clone()),
        _ => None,
    }
}

/// The deal's videos as links dx can open (only YouTube is known to be used).
fn video_links(payload: &Value) -> Vec<String> {
    payload["carousel"]["dealVideos"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| {
            let provider = v["provider"].as_str()?.to_ascii_lowercase();
            let id = ["media", "id", "baseURL"].iter().find_map(|k| v[*k].as_str().filter(|s| !s.is_empty()))?;
            (provider == "youtube").then(|| format!("https://www.youtube.com/watch?v={id}"))
        })
        .collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = deal_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(url, &[]).await.map_err(|e| match e.code {
        "HTTP_FORBIDDEN" => ExtractError::blocked("groupon.com"),
        _ => e,
    })?;
    if html.contains("<title>Just a moment...</title>") {
        return Err(ExtractError::blocked("groupon.com"));
    }
    let marker = Regex::new(r"(?:var\s+|window\.)payload\s*=\s*").expect("payload pattern");
    let payload = json_after_re(&html, &marker).unwrap_or(Value::Null);
    let entries = video_links(&payload).into_iter().map(|u| Entry { url: u, ..Default::default() }).collect();
    Ok(Extracted::Playlist(Playlist {
        id: id.clone(),
        title: meta(&html, &["og:title"]).unwrap_or(id),
        extractor: "Groupon".into(),
        webpage_url: url.split('#').next().unwrap_or(url).to_string(),
        uploader: None,
        entries,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(
            deal_id("https://www.groupon.com/deals/bikram-yoga-huntington-beach-2#ooid=tubGNycTo_9Uxg82uESj4i61EYX8nyuf").as_deref(),
            Some("bikram-yoga-huntington-beach-2")
        );
        assert_eq!(deal_id("https://www.groupon.com/local"), None);
    }

    #[test]
    fn payload() {
        let html = "<script>window.payload = {\"carousel\": {\"dealVideos\": [{\"provider\": \"YouTube\", \"media\": \"fk6OhWpXgIQ\"}, {\"provider\": \"other\", \"id\": \"x\"}]}};\n</script>";
        let marker = Regex::new(r"(?:var\s+|window\.)payload\s*=\s*").unwrap();
        let p = json_after_re(html, &marker).unwrap();
        assert_eq!(video_links(&p), vec!["https://www.youtube.com/watch?v=fk6OhWpXgIQ".to_string()]);
    }
}
