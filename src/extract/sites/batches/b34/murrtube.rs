//! Murrtube videos (`murrtube.net/v/<code>`, `murrtube.net/videos/<slug>-<uuid>`): past the site's age check (a form
//! anyone may submit, as yt-dlp does), the page's app data gives the HLS link, title, description, uploader, counts
//! and tags.

use super::common::{attrs, media, rx, search, start_tag_by_id};
use crate::extract::util::{date_from_unix, jstr, ju64, meta, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Result};
use serde_json::Value;

const BASE: &str = "https://murrtube.net";

fn video_id(url: &str) -> Option<String> {
    search(
        url,
        &[r"^https?://murrtube\.net/(?:v/|videos/[a-z0-9-]+?-)([A-Z0-9]{4}|[a-f0-9]{8}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{12})(?:[/?#]|$)"],
    )
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// `name=value` pairs of the `Set-Cookie` headers of a response.
fn set_cookies(h: &reqwest::header::HeaderMap) -> Vec<String> {
    h.get_all(reqwest::header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .filter_map(|v| v.split(';').next())
        .map(|s| s.trim().to_string())
        .filter(|s| s.contains('='))
        .collect()
}

/// Cookies `old` updated with `new` (same name replaced).
fn merge_cookies(old: &[String], new: &[String]) -> Vec<String> {
    let name = |c: &str| c.split('=').next().unwrap_or("").to_string();
    let mut out: Vec<String> = old.iter().filter(|c| !new.iter().any(|n| name(n) == name(c))).cloned().collect();
    out.extend(new.iter().cloned());
    out
}

/// The session cookies after answering the age check ("I'm 18 or older").
async fn age_cookies(http: &Http) -> Result<Vec<String>> {
    let (_, home, cookies) = http.get_with_cookies(BASE, &[]).await?;
    let token = search(&home, &[r#"name="authenticity_token"\s+value="([^"]+)""#, r#"name="csrf-token"\s+content="([^"]+)""#]);
    let Some(token) = token else { return Ok(cookies) };
    let body = url::form_urlencoded::Serializer::new(String::new()).append_pair("authenticity_token", &token).finish();
    let mut req = http
        .no_redirect_client()
        .post(format!("{BASE}/accept_age_check"))
        .header("User-Agent", &http.user_agent)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .header("Referer", format!("{BASE}/"))
        .body(body);
    if !cookies.is_empty() {
        req = req.header("Cookie", cookies.join("; "));
    }
    let r = req.send().await.map_err(|e| ExtractError::new("NETWORK", format!("murrtube.net: {e}")))?;
    Ok(merge_cookies(&cookies, &set_cookies(r.headers())))
}

/// The hex directory of a storage link (`https://storage.murrtube.net/03c/<hash>/thumbnail.jpg`).
fn storage_hash(u: &str) -> Option<String> {
    search(u, &[r"/([\da-f]{16,})/[^/]+$"])
}

fn app_data(page: &str) -> Option<Value> {
    let tag = start_tag_by_id(page, "app")?;
    serde_json::from_str(attrs(&tag).get("data-page")?).ok()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let short = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let cookies = age_cookies(http).await?;
    let cookie = cookies.join("; ");
    let hdrs: Vec<(&str, &str)> = if cookie.is_empty() { vec![] } else { vec![("Cookie", cookie.as_str())] };
    let (_, page) = http.get_text(url, &hdrs).await?;
    if let Some(d) = app_data(&page) {
        let v = &d["props"]["medium"];
        if v.is_object() {
            let hls = jstr(v, &["hls_url"]).ok_or_else(|| ExtractError::unavailable("Murrtube: this video has no stream (yet)"))?;
            let id = jstr(v, &["thumbnail_url"]).and_then(|t| storage_hash(&t)).or_else(|| storage_hash(&hls)).unwrap_or(short.clone());
            let title = jstr(v, &["title"]).unwrap_or_else(|| short.clone());
            let mut m = media("Murrtube", &id, &title, url);
            m.formats = vec![Format::hls("hls", &hls)];
            m.description = jstr(v, &["description"]);
            m.uploader = jstr(v, &["user", "name"]);
            m.uploader_id = jstr(v, &["user", "slug"]);
            m.duration = ju64(v, &["duration"]).map(|d| d as f64);
            m.view_count = ju64(v, &["views_count"]);
            m.like_count = ju64(v, &["likes_count"]);
            m.thumbnail = jstr(v, &["thumbnail_url"]);
            m.timestamp = jstr(v, &["published_at"]).or_else(|| jstr(v, &["created_at"])).and_then(|t| unix_from_iso(&t));
            m.upload_date = m.timestamp.map(date_from_unix);
            m.tags = v["tags"].as_array().into_iter().flatten().filter_map(|t| jstr(t, &["name"])).collect();
            m.age_limit = Some(18);
            return Ok(Extracted::Video(m));
        }
    }
    // The older page: a `<video id="video" data-url="...index.m3u8">` player.
    let tag = start_tag_by_id(&page, "video").ok_or_else(|| ExtractError::unavailable("Murrtube: no video on the page"))?;
    let playlist = attrs(&tag).get("data-url").cloned().ok_or_else(|| ExtractError::unavailable("Murrtube: no video link"))?;
    let playlist = playlist.split('?').next().unwrap_or(&playlist).to_string();
    let id = search(&playlist, &[r"/([\da-f]+)/index\.m3u8"]).unwrap_or(short);
    let title = meta(&page, &["og:title"]).map(|t| rx(r"\s*[-|]\s*Murrtube$").replace(&t, "").to_string()).unwrap_or_else(|| id.clone());
    let mut m = media("Murrtube", &id, &title, url);
    m.formats = vec![Format::hls("hls", &playlist)];
    m.description = meta(&page, &["og:description"]);
    m.age_limit = Some(18);
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_data() {
        assert_eq!(video_id("https://murrtube.net/v/0J2Q").as_deref(), Some("0J2Q"));
        assert_eq!(
            video_id("https://murrtube.net/videos/inferno-x-skyler-148b6f2a-fdcc-4902-affe-9c0f41aaaca0").as_deref(),
            Some("148b6f2a-fdcc-4902-affe-9c0f41aaaca0")
        );
        assert!(video_id("https://murrtube.net/stormy").is_none());
        assert_eq!(
            storage_hash("https://storage.murrtube.net/03c/8442998c52134968d9caa36e473e1a6bac6ca/thumbnail.jpg").as_deref(),
            Some("8442998c52134968d9caa36e473e1a6bac6ca")
        );
        let page = r#"<div id="app" data-page="{&quot;props&quot;:{&quot;medium&quot;:{&quot;title&quot;:&quot;T&quot;}}}"></div>"#;
        assert_eq!(app_data(page).unwrap()["props"]["medium"]["title"], "T");
        assert_eq!(merge_cookies(&["a=1".into(), "b=2".into()], &["a=3".into()]), vec!["b=2".to_string(), "a=3".to_string()]);
    }
}
