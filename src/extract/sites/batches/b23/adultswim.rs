//! Adult Swim (`adultswim.com/videos/<show>/<episode>`, and `/videos/<show>` as a playlist of its videos), through
//! the site's GraphQL search API. An episode's streams come from Turner's NGTV media API (`medium.ngtv.io`): the
//! unprotected and AES-128 ("bulkaes") HLS ladders, the ones marked `spe` signed with an Akamai token from
//! `token.ngtv.io` (asked with the web player's public app id), and the site's own stream assets. Episodes that need a
//! TV-provider sign-in answer LOGIN_REQUIRED.

use super::common::{get_status, re};
use crate::extract::util::{jnum, jstr, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::OnceLock;

/// CDN_TOKEN_APP_ID of the site's web player (a public app id every browser gets, as yt-dlp uses it).
const APP_ID: &str = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJhcHBJZCI6ImFzLXR2ZS1kZXNrdG9wLXB0enQ2bSIsInByb2R1Y3QiOiJ0dmUiLCJuZXR3b3JrIjoiYXMiLCJwbGF0Zm9ybSI6ImRlc2t0b3AiLCJpYXQiOjE1MzI3MDIyNzl9.BzSCk-WYOZ2GMCIaeVb8zWnzhlgnXuJTCu0jGp_VaZE";

/// (show slug, episode slug).
fn slugs(url: &str) -> Option<(String, Option<String>)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"^https?://(?:www\.)?adultswim\.com/videos/([^/?#]+)(?:/([^/?#]+))?").captures(url)?;
    Some((c[1].to_string(), c.get(2).map(|m| m.as_str().to_string())))
}

pub fn matches(url: &str) -> bool {
    slugs(url).is_some()
}

/// GraphQL strings: the slugs come from the link, so quotes and backslashes are escaped.
fn gql_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_default()
}

fn query(show: &str, episode: Option<&str>) -> String {
    let inner = match episode {
        Some(ep) => format!(
            "title\n    getVideoBySlug(slug:{}) {{\n      _id\n      auth\n      description\n      duration\n      episodeNumber\n      launchDate\n      mediaID\n      seasonNumber\n      poster\n      title\n      tvRating\n    }}",
            gql_str(ep)
        ),
        None => "metaDescription\n    title\n    videos(first:1000,sort:[\"episode_number\"]) {\n      edges {\n        node {\n           _id\n           slug\n           title\n        }\n      }\n    }".to_string(),
    };
    format!("query {{\n  getShowBySlug(slug:{}) {{\n    {inner}\n  }}\n}}", gql_str(show))
}

/// yt-dlp's `parse_age_limit` for US TV ratings.
fn age_limit(rating: &str) -> Option<u32> {
    match rating.to_ascii_uppercase().replace(' ', "-").as_str() {
        "TV-Y" | "TV-G" | "TV-PG" => Some(0),
        "TV-Y7" => Some(7),
        "TV-14" => Some(14),
        "TV-MA" => Some(17),
        _ => None,
    }
}

/// The path an Akamai SPE token covers: the manifest's directory with a `*`.
fn secure_path(u: &str) -> Option<String> {
    let rest = u.split_once("://")?.1;
    let path = &rest[rest.find('/')?..];
    let path = path.split('?').next().unwrap_or(path);
    Some(format!("{}*", &path[..=path.rfind('/')?]))
}

fn xml_text(xml: &str, tag: &str) -> Option<String> {
    let start = xml.find(&format!("<{tag}>"))? + tag.len() + 2;
    let end = start + xml[start..].find(&format!("</{tag}>"))?;
    Some(xml[start..end].trim().to_string()).filter(|s| !s.is_empty())
}

async fn spe_token(http: &Http, m3u8: &str) -> Result<String> {
    let path = secure_path(m3u8).ok_or_else(|| ExtractError::parse("Adult Swim: bad stream link"))?;
    let u = format!("https://token.ngtv.io/token/token_spe?path={}&appId={APP_ID}", crate::extract::util::enc(&path));
    let (_, xml) = http.get_text(&u, &[]).await?;
    if let Some(msg) = xml_text(&xml, "msg") {
        return Err(ExtractError::unavailable(format!("Adult Swim: {msg}")));
    }
    Ok(match xml_text(&xml, "token") {
        Some(t) => format!("{m3u8}?hdnea={t}"),
        None => m3u8.to_string(),
    })
}

/// The HLS ladders of an NGTV media id (yt-dlp's `_extract_ngtv_info`), and the runtime.
async fn ngtv(http: &Http, media_id: &str) -> Result<(Vec<Format>, Option<f64>)> {
    let v = http.get_json(&format!("https://medium.ngtv.io/media/{media_id}/tv"), &[]).await?;
    let tv = &v["media"]["tv"];
    let mut out = Vec::new();
    let mut duration = None;
    for kind in ["unprotected", "bulkaes"] {
        let s = &tv[kind];
        let Some(mut u) = jstr(s, &["secureUrl"]).or_else(|| jstr(s, &["url"])) else { continue };
        if jstr(s, &["playlistProtection"]).as_deref() == Some("spe") {
            u = spe_token(http, &u).await?;
        }
        out.push(Format::hls(&format!("hls-{kind}"), &u));
        duration = jnum(s, &["totalRuntime"]).or(duration);
    }
    if out.is_empty() && tv.as_object().is_some_and(|o| !o.is_empty()) {
        return Err(ExtractError::drm("Adult Swim"));
    }
    Ok((out, duration))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (show, episode) = slugs(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let r = http.post_json("https://www.adultswim.com/api/search", &json!({"query": query(&show, episode.as_deref())}), &[]).await?;
    let data = &r["data"]["getShowBySlug"];
    if !data.is_object() {
        return Err(ExtractError::unavailable("Adult Swim: show not found"));
    }
    let Some(ep) = episode else {
        let entries = data["videos"]["edges"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|e| {
                let slug = jstr(&e["node"], &["slug"])?;
                Some(Entry {
                    url: format!("https://www.adultswim.com/videos/{show}/{slug}"),
                    id: jstr(&e["node"], &["_id"]),
                    title: jstr(&e["node"], &["title"]),
                    ..Default::default()
                })
            })
            .collect();
        return Ok(Extracted::Playlist(Playlist {
            id: show.clone(),
            title: jstr(data, &["title"]).unwrap_or(show),
            extractor: "AdultSwim".into(),
            webpage_url: url.into(),
            entries,
            ..Default::default()
        }));
    };
    let video = &data["getVideoBySlug"];
    if !video.is_object() {
        return Err(ExtractError::unavailable("Adult Swim: video not found"));
    }
    let id = jstr(video, &["_id"]).unwrap_or_else(|| ep.clone());
    let auth = video["auth"].as_bool() == Some(true);
    let mut formats = Vec::new();
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    let mut duration = jnum(video, &["duration"]);
    if !auth {
        if let Some(mid) = jstr(video, &["mediaID"]) {
            let (f, d) = ngtv(http, &mid).await?;
            formats.extend(f);
            duration = duration.or(d);
        }
        let assets = http.get_json(&format!("https://www.adultswim.com/api/shows/v1/videos/{id}?fields=stream"), &[]).await.unwrap_or(Value::Null);
        for a in assets["data"]["video"]["stream"]["assets"].as_array().into_iter().flatten() {
            let Some(u) = jstr(a, &["url"]) else { continue };
            let mime = jstr(a, &["mime_type"]).unwrap_or_default();
            let ext = crate::extract::util::url_ext(&u).unwrap_or_default();
            if ext == "m3u8" || mime.contains("mpegurl") {
                if !formats.iter().any(|f: &Format| f.url.split('?').next() == u.split('?').next()) {
                    formats.push(Format::hls("hls", &u));
                }
            } else if matches!(ext.as_str(), "scc" | "ttml" | "vtt") {
                subtitles.entry("en".into()).or_default().push(Subtitle { url: u, ext, name: None });
            }
        }
    }
    if formats.is_empty() {
        return Err(if auth {
            ExtractError::login("Adult Swim: this episode needs a TV provider sign-in, which dx doesn't support")
        } else {
            ExtractError::unavailable("Adult Swim: no stream for this video")
        });
    }
    // Turner's CDN answers Akamai's "Access Denied" outside the US.
    let refused = match get_status(http, &formats[0].url, &[]).await {
        Ok((status, _, _)) => status == 403,
        Err(e) => e.code == "BLOCKED",
    };
    if refused {
        return Err(ExtractError::new("GEO_BLOCKED", "Adult Swim: the video CDN refuses your country (Adult Swim plays only in the US; try --proxy)"));
    }
    let ep_title = jstr(video, &["title"]).unwrap_or_else(|| id.clone());
    let series = jstr(data, &["title"]);
    let ts = jstr(video, &["launchDate"]).and_then(|d| unix_from_iso(&d));
    Ok(Extracted::Video(Media {
        id,
        title: match &series {
            Some(s) => format!("{s} - {ep_title}"),
            None => ep_title,
        },
        extractor: "AdultSwim".into(),
        webpage_url: url.into(),
        description: jstr(video, &["description"]).map(|d| d.trim().to_string()),
        duration,
        timestamp: ts,
        upload_date: ts.map(crate::extract::util::date_from_unix),
        age_limit: jstr(video, &["tvRating"]).and_then(|r| age_limit(&r)),
        thumbnail: jstr(video, &["poster"]),
        channel: series,
        formats,
        subtitles,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_helpers() {
        assert_eq!(slugs("http://adultswim.com/videos/rick-and-morty/pilot"), Some(("rick-and-morty".into(), Some("pilot".into()))));
        assert_eq!(slugs("http://www.adultswim.com/videos/attack-on-titan"), Some(("attack-on-titan".into(), None)));
        assert!(!matches("https://www.adultswim.com/streams"));
        assert!(query("a\"b", Some("p")).contains(r#"getShowBySlug(slug:"a\"b")"#));
        assert!(query("x", None).contains("videos(first:1000"));
        assert_eq!(age_limit("TV-MA"), Some(17));
        assert_eq!(secure_path("https://x.cdn.com/adultswim/a/b/hls/x.m3u8?q=1").as_deref(), Some("/adultswim/a/b/hls/*"));
        assert_eq!(xml_text("<auth><token>exp=1~hmac=ab</token></auth>", "token").as_deref(), Some("exp=1~hmac=ab"));
        assert_eq!(xml_text("<auth><error><msg>No</msg></error></auth>", "msg").as_deref(), Some("No"));
    }
}
