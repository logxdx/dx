//! Glomex: the player embed (`player.glomex.com/integration/<n>/iframe-player.html?integrationId=..&playlistId=..`)
//! and video pages (`video.glomex.com/<section>/v-<id>-<slug>`), through the integration API: one video, or a
//! playlist (`pl-`, `rl-`, `cl-` ids).

use crate::extract::util::{date_from_unix, host, jnum, jstr, path_parts, query_param, smuggle_referer, unsmuggle_referer, url_ext};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Thumbnail};
use serde_json::Value;

const API: &str = "https://integration-cloudfront-eu-west-1.mes.glomex.cloud/";
const DEFAULT_ORIGIN: &str = "https://player.glomex.com/";
const SITE_INTEGRATION: &str = "19syy24xjn1oqlpc";

#[derive(Debug, PartialEq)]
enum Kind {
    /// (playlist id, integration id)
    Embed(String, Option<String>),
    Page(String),
}

fn kind(url: &str) -> Option<Kind> {
    let (url, _) = unsmuggle_referer(url);
    let h = host(&url);
    let p = path_parts(&url);
    match h.as_str() {
        "player.glomex.com" => match p.as_slice() {
            [i, _, f] if i == "integration" && f == "iframe-player.html" => {
                query_param(&url, "playlistId").filter(|s| !s.is_empty()).map(|id| Kind::Embed(id, query_param(&url, "integrationId")))
            }
            _ => None,
        },
        "video.glomex.com" => match p.as_slice() {
            [_, slug, ..] if slug.starts_with("v-") => {
                let id: String = slug[2..].chars().take_while(|c| *c != '-').collect();
                (!id.is_empty()).then(|| Kind::Page(format!("v-{id}")))
            }
            _ => None,
        },
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn media(v: &Value, fallback_id: &str) -> Result<Media> {
    if jstr(v, &["error_code"]).as_deref() == Some("contentGeoblocked") {
        return Err(ExtractError::new("GEO_BLOCKED", "Glomex: this video is not available in your country"));
    }
    let mut formats = Vec::new();
    for (fid, u) in v["source"].as_object().into_iter().flatten() {
        let Some(u) = u.as_str().filter(|u| u.starts_with("http")) else { continue };
        let ext = url_ext(u).unwrap_or_default();
        let mut f = match ext.as_str() {
            "m3u8" => Format::hls(fid, u),
            "mp4" | "m4v" | "webm" if fid != "seo_content_url" => Format::http(fid, u, &ext),
            _ => continue,
        };
        f.language = jstr(v, &["language"]);
        formats.push(f);
    }
    let mut thumbs: Vec<Thumbnail> = Vec::new();
    for img in v["images"].as_array().into_iter().flatten().chain(std::iter::once(&v["image"])) {
        if let Some(u) = jstr(img, &["url"]) {
            let u = format!("{u}/profile:player-960x540");
            if !thumbs.iter().any(|t| t.url == u) {
                thumbs.push(Thumbnail { url: u, width: Some(960), height: Some(540) });
            }
        }
    }
    let ts = v["created_at"].as_i64();
    Ok(Media {
        id: jstr(v, &["clip_id"]).unwrap_or_else(|| fallback_id.to_string()),
        title: jstr(v, &["title"]).unwrap_or_else(|| fallback_id.to_string()),
        extractor: "glomex:embed".into(),
        description: jstr(v, &["description"]),
        duration: jnum(v, &["clip_duration"]).map(|ms| ms / 1000.0),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnail: thumbs.first().map(|t| t.url.clone()),
        thumbnails: thumbs,
        formats,
        ..Default::default()
    })
}

fn embed_url(id: &str, integration: &str) -> String {
    format!("https://player.glomex.com/integration/1/iframe-player.html?playlistId={id}&integrationId={integration}")
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (bare, origin) = unsmuggle_referer(url);
    let (id, integration, origin) = match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Embed(id, integration) => {
            let i = integration.ok_or_else(|| ExtractError::new("EXTRACTOR_FAILED", "Glomex: no integrationId in the player link"))?;
            (id, i, origin.unwrap_or_else(|| DEFAULT_ORIGIN.into()))
        }
        Kind::Page(id) => (id, SITE_INTEGRATION.to_string(), bare.clone()),
    };
    let api = format!(
        "{API}?integration_id={}&playlist_id={}&current_url={}",
        crate::extract::util::enc(&integration),
        crate::extract::util::enc(&id),
        crate::extract::util::enc(&origin)
    );
    let d = http.get_json(&api, &[]).await?;
    let videos = d["videos"].as_array().cloned().unwrap_or_default();
    match videos.len() {
        0 => Err(ExtractError::unavailable(format!("Glomex: no videos found for {id}"))),
        1 => {
            let mut m = media(&videos[0], &id)?;
            m.webpage_url = bare;
            Ok(Extracted::Video(m))
        }
        _ => Ok(Extracted::Playlist(Playlist {
            id: id.clone(),
            title: jstr(&d, &["title"]).unwrap_or_else(|| id.clone()),
            extractor: "glomex:embed".into(),
            webpage_url: bare,
            uploader: None,
            entries: videos
                .iter()
                .filter_map(|v| {
                    let cid = jstr(v, &["clip_id"])?;
                    Some(Entry {
                        url: smuggle_referer(&embed_url(&cid, &integration), &origin),
                        title: jstr(v, &["title"]),
                        duration: jnum(v, &["clip_duration"]).map(|ms| ms / 1000.0),
                        id: Some(cid),
                        uploader: None,
                    })
                })
                .collect(),
        })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(
            kind("https://video.glomex.com/sport/v-cb24uwg77hgh-nach-2-0-sieg-guardiola-mit-mancity-vor-naechstem-titel"),
            Some(Kind::Page("v-cb24uwg77hgh".into()))
        );
        assert_eq!(
            kind("https://player.glomex.com/integration/1/iframe-player.html?integrationId=4059a013k56vb2yd&playlistId=v-cfa6lye0dkdd-sf"),
            Some(Kind::Embed("v-cfa6lye0dkdd-sf".into(), Some("4059a013k56vb2yd".into())))
        );
        assert!(matches("https://player.glomex.com/integration/1/iframe-player.html?origin=fullpage&integrationId=19syy24xjn1oqlpc&playlistId=rl-vcb49w1fb592p&playlistIndex=0"));
        assert!(!matches("https://player.glomex.com/integration/1/iframe-player.html?integrationId=x"));
        assert!(!matches("https://video.glomex.com/sport/"));
    }

    #[test]
    fn parse() {
        let v = serde_json::json!({"clip_id": "v-cb24", "title": "T", "clip_duration": 29600, "created_at": 1619895017, "language": "de",
            "source": {"hls": "https://cdn/v2/x/stream.m3u8", "progressive": "https://cdn/v2/x/stream.mp4", "first_frame": "https://cdn/x.jpg",
                "seo_content_url": "https://idx/x.mp4"}, "image": {"url": "https://i.glomex/x"}});
        let m = media(&v, "v-cb24").unwrap();
        assert_eq!(m.formats.len(), 2);
        assert_eq!(m.duration, Some(29.6));
        assert_eq!(m.upload_date.as_deref(), Some("20210501"));
        assert_eq!(m.thumbnails[0].url, "https://i.glomex/x/profile:player-960x540");
        assert_eq!(media(&serde_json::json!({"error_code": "contentGeoblocked"}), "x").unwrap_err().code, "GEO_BLOCKED");
    }
}
