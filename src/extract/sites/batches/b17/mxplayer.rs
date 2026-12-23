//! Amazon MX Player (`mxplayer.in`): movies, shorts and episodes (`/movie|shorts|show/<show>/<season>/<slug>-<id>`),
//! seasons (`/show/<show>/seasons/<slug>-<id>`), shows (`/show/<slug>-<id>`) and the `/detail/<type>/<id>` links that
//! the SEO API resolves. Pages carry `window.__mxs__` (the entity and its HLS/DASH streams). Since MX Player became
//! part of Prime Video, its pages redirect to primevideo.com, which is DRM-only: those answer DRM_PROTECTED.

use crate::extract::util::{host, url_join, url_ext};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Thumbnail};
use serde_json::Value;

const BASE: &str = "https://www.mxplayer.in";

#[derive(Debug, PartialEq)]
enum Kind {
    Video(String),
    Season(String),
    Show(String),
    /// (`episode|movie|season|shorts|tvshow`, id).
    Redirect(String, String),
}

fn kind(url: &str) -> Option<Kind> {
    let b = r"^https?://(?:www\.)?mxplayer\.in/";
    let re = |p: &str| crate::extract::util::regex_cached(&format!("{b}{p}")).ok();
    if let Some(c) = re(r"detail/(episode|movie|season|shorts|tvshow)/([0-9a-f]{32})(?:[/?#]|$)")?.captures(url) {
        return Some(Kind::Redirect(c[1].to_string(), c[2].to_string()));
    }
    if let Some(c) = re(r"show/[\w-]+/seasons/[\w-]+-([0-9a-f]{32})(?:[/?#]|$)")?.captures(url) {
        return Some(Kind::Season(c[1].to_string()));
    }
    // `show/<show>/<season>/<slug>-<id>` (not `seasons/`), `movie/…`, `shorts/…`.
    if let Some(c) = re(r"(?:movie|shorts|show/[\w-]+/([\w-]+))/[\w-]+-([0-9a-f]{32})(?:[/?#]|$)")?.captures(url) {
        if c.get(1).map(|m| m.as_str()) != Some("seasons") {
            return Some(Kind::Video(c[2].to_string()));
        }
    }
    if let Some(c) = re(r"show/[\w-]+-([0-9a-f]{32})(?:[/?#]|$)")?.captures(url) {
        return Some(Kind::Show(c[1].to_string()));
    }
    None
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// The page's `window.__mxs__` data.
async fn mxs(http: &Http, url: &str) -> Result<Value> {
    let (final_url, html) = http.get_text(url, &[]).await?;
    if host(&final_url).ends_with("primevideo.com") {
        return Err(ExtractError::new(
            "DRM_PROTECTED",
            "MX Player: this title has moved to Prime Video, which is DRM-protected and which dx doesn't download",
        ));
    }
    if let Some(c) = crate::extract::util::regex_cached(r#"(?s)class="[^"]*\bsub-message\b[^"]*"[^>]*>(.*?)</"#).unwrap().captures(&html) {
        let msg = super::common::clean_html(&c[1]);
        if !msg.is_empty() {
            return Err(ExtractError::new("GEO_BLOCKED", format!("MX Player: {msg}")));
        }
    }
    crate::extract::util::json_after_re(&html, &crate::extract::util::regex_cached(r"window\.__mxs__\s*=").unwrap()).ok_or_else(|| ExtractError::parse("MX Player: no page data"))
}

fn clean(v: &Value) -> Option<String> {
    v.as_str().map(super::common::clean_html).filter(|s| !s.is_empty())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Redirect(_, _) => {
            let path = url::Url::parse(url).map(|u| u.path().to_string()).unwrap_or_default();
            let d = http.get_json(&format!("https://seo.mxplayer.in/v1/api/seo/get-url-details?url={}", crate::extract::util::enc(&path)), &[]).await?;
            let r = d["data"]["redirect"].as_str().ok_or_else(|| ExtractError::parse("MX Player: unable to resolve the redirect URL"))?;
            let next = url_join(&format!("{BASE}/"), r);
            if !matches!(kind(&next), Some(Kind::Video(_) | Kind::Season(_) | Kind::Show(_))) {
                return Err(ExtractError::unsupported(&next));
            }
            Ok(Extracted::Url { url: next })
        }
        Kind::Video(id) => video(http, url, &id).await,
        Kind::Season(id) => {
            let m = mxs(http, url).await?;
            let e = &m["entities"][&id];
            let title = [clean(&e["container"]["title"]), clean(&e["title"])].into_iter().flatten().collect::<Vec<_>>().join(" - ");
            let api = e["tabs"].as_array().into_iter().flatten().find_map(|t| t["api"].as_str()).ok_or_else(|| ExtractError::parse("MX Player: no season API"))?;
            let api = url_join("https://api.mxplayer.in/v1/web/", api);
            let mut entries = Vec::new();
            let mut next: Option<String> = None;
            for _ in 0..100 {
                let u = match &next {
                    Some(q) => merge_query(&api, q),
                    None => api.clone(),
                };
                let d = http.get_json(&u, &[]).await?;
                let items: Vec<&Value> = d["items"].as_array().into_iter().flatten().filter(|i| i["shareUrl"].is_string()).collect();
                for i in &items {
                    entries.push(Entry {
                        url: url_join(&format!("{BASE}/"), i["shareUrl"].as_str().unwrap_or_default()),
                        id: i["id"].as_str().map(str::to_string),
                        title: clean(&i["title"]),
                        duration: i["duration"].as_f64(),
                        ..Default::default()
                    });
                }
                next = d["next"].as_str().filter(|n| !n.is_empty()).map(str::to_string);
                if items.len() < 10 || next.is_none() {
                    break;
                }
            }
            Ok(Extracted::Playlist(Playlist { id: id.clone(), title: if title.is_empty() { id } else { title }, extractor: "mxplayer:season".into(), webpage_url: url.into(), entries, ..Default::default() }))
        }
        Kind::Show(id) => {
            let m = mxs(http, url).await?;
            let e = &m["entities"][&id];
            let entries = e["tabs"]
                .as_array()
                .into_iter()
                .flatten()
                .flat_map(|t| t["containers"].as_array().into_iter().flatten())
                .filter_map(|c| c["id"].as_str())
                .map(|s| Entry { url: format!("{BASE}/detail/season/{s}"), id: Some(s.to_string()), ..Default::default() })
                .collect();
            Ok(Extracted::Playlist(Playlist { id: id.clone(), title: clean(&e["title"]).unwrap_or(id), extractor: "mxplayer:show".into(), webpage_url: url.into(), entries, ..Default::default() }))
        }
    }
}

/// `api` with the parameters of query string `q` set (yt-dlp's `query=` on a link that has one).
fn merge_query(api: &str, q: &str) -> String {
    let Ok(mut u) = url::Url::parse(api) else { return api.to_string() };
    let new: Vec<(String, String)> = url::form_urlencoded::parse(q.trim_start_matches('?').as_bytes()).into_owned().collect();
    let mut pairs: Vec<(String, String)> = u.query_pairs().into_owned().filter(|(k, _)| !new.iter().any(|(n, _)| n == k)).collect();
    pairs.extend(new);
    u.query_pairs_mut().clear().extend_pairs(pairs);
    u.to_string()
}

async fn video(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let m = mxs(http, url).await?;
    let base = |k: &str| m["config"][k].as_str().filter(|u| u.starts_with("http")).map(|u| format!("{}/", u.trim_end_matches('/')));
    let cdn = base("videoCdnBaseUrl").unwrap_or_else(|| format!("{BASE}/"));
    let img = base("imageBaseUrl").unwrap_or_else(|| format!("{BASE}/"));
    let e = &m["entities"][id];
    if !e.is_object() {
        return Err(ExtractError::unavailable("MX Player: video not found"));
    }
    let stream = &e["stream"];
    if stream["drmProtect"].as_bool() == Some(true) {
        return Err(ExtractError::drm("MX Player"));
    }
    let mut links: Vec<String> = Vec::new();
    for v in stream["thirdParty"].as_object().into_iter().flat_map(|o| o.values()) {
        if let Some(u) = v.as_str().filter(|u| u.starts_with("http")) {
            links.push(u.to_string());
        }
    }
    for s in [stream, &stream["mxplay"]] {
        for k in ["hls", "dash"] {
            if let Some(u) = s[k]["high"].as_str().filter(|u| !u.is_empty()) {
                links.push(url_join(&cdn, u));
            }
        }
    }
    let mut formats: Vec<Format> = Vec::new();
    for u in links {
        if formats.iter().any(|f| f.url == u) {
            continue;
        }
        match url_ext(&u).as_deref() {
            Some("m3u8") => formats.push(Format::hls(&format!("hls-{}", formats.len()), &u)),
            Some("mpd") => formats.push(Format::dash(&format!("dash-{}", formats.len()), &u)),
            _ => {}
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("MX Player returned no streams"));
    }
    let thumbnails: Vec<Thumbnail> = ["imageInfo", "titleContentImageInfo"]
        .iter()
        .flat_map(|k| e[*k].as_array().into_iter().flatten())
        .filter_map(|t| Some(Thumbnail { url: url_join(&img, t["url"].as_str()?), width: t["width"].as_u64().map(|x| x as u32), height: t["height"].as_u64().map(|x| x as u32) }))
        .collect();
    let ts = e["publishTime"].as_str().and_then(crate::extract::util::unix_from_iso);
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title: clean(&e["title"]).unwrap_or_else(|| id.to_string()),
        extractor: "mxplayer".into(),
        webpage_url: url.to_string(),
        description: clean(&e["description"]),
        duration: e["duration"].as_f64(),
        age_limit: e["rating"].as_u64().map(|r| r as u32),
        view_count: e["viewCount"].as_u64(),
        timestamp: ts,
        upload_date: ts.map(crate::extract::util::date_from_unix),
        channel: clean(&e["container"]["container"]["title"]),
        tags: e["tags"].as_array().into_iter().flatten().filter_map(|t| clean(&t["name"])).collect(),
        thumbnail: thumbnails.first().map(|t| t.url.clone()),
        thumbnails,
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds() {
        let v = |s: &str| Some(Kind::Video(s.into()));
        assert_eq!(kind("https://www.mxplayer.in/show/watch-my-girlfriend-is-an-alien/season-1/episode-1-online-9d2013d31d5835bb8400e3b3c5e7bb72"), v("9d2013d31d5835bb8400e3b3c5e7bb72"));
        assert_eq!(kind("https://www.mxplayer.in/shorts/watch-official-trailer-made-in-india-a-titan-story-online-c36b0ad18e56f1da0743ad826fe9e14b"), v("c36b0ad18e56f1da0743ad826fe9e14b"));
        assert_eq!(kind("https://www.mxplayer.in/movie/watch-thiruchitrambalam-movie-online-fbba39c1fdf8b14cffcea05f0635da84"), v("fbba39c1fdf8b14cffcea05f0635da84"));
        assert_eq!(kind("https://www.mxplayer.in/show/watch-campus-beats/seasons/season-4-925794ae840c597b3c36f2d8f2f138b8"), Some(Kind::Season("925794ae840c597b3c36f2d8f2f138b8".into())));
        assert_eq!(kind("https://www.mxplayer.in/show/watch-bhaukaal-series-online-775ad3b682fde6a608559a60986b230d"), Some(Kind::Show("775ad3b682fde6a608559a60986b230d".into())));
        assert_eq!(kind("https://www.mxplayer.in/detail/tvshow/e7c68fb3951e61986af073a719c2ee4f"), Some(Kind::Redirect("tvshow".into(), "e7c68fb3951e61986af073a719c2ee4f".into())));
        assert_eq!(kind("https://www.mxplayer.in/"), None);
        assert_eq!(merge_query("https://api.mxplayer.in/v1/web/detail/tab/x?type=season&id=1", "?id=1&next=abc"), "https://api.mxplayer.in/v1/web/detail/tab/x?type=season&id=1&next=abc");
    }
}
