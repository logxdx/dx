//! STACOMMU and THEATER COMPLEX TOWN (yt-dlp's StacommuVOD, StacommuLive, TheaterComplexTownVOD,
//! TheaterComplexTownPPV), two sites on the WRESTLE UNIVERSE platform: `stacommu.jp/[en/]videos/episodes/<id>`,
//! `stacommu.jp/[en/]live/<id>`, `theater-complex.town/[en|ja/]videos/episodes/<id>` and
//! `theater-complex.town/[en|ja/](ppv|live)/<id>`.
//!
//! Details come from the public API (`/v1/videoEpisodes/<id>` or `/v1/events/<id>`, else the page's Next.js
//! data); the stream from `:watch` (VODs) or `:watchArchive` (events). Free videos play without an account. Paid
//! ones need a member's session: the site's `token` cookie (a Firebase ID token, through `--cookies`) is sent as
//! the Bearer token. yt-dlp also sends a fresh RSA public key so the API can return an AES key for encrypted
//! streams; dx has no RSA, so an encrypted stream answers EXTRACT_FAILED.

use super::common::{next_data, now_unix, rx};
use crate::extract::util::{base64_decode, date_from_unix, jnum, jstr};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::{json, Value};
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq)]
enum Site {
    Stacommu,
    Theater,
}

impl Site {
    fn api(self) -> &'static str {
        match self {
            Site::Stacommu => "https://api.stacommu.jp/v1",
            Site::Theater => "https://api.theater-complex.town/v1",
        }
    }
    fn home(self) -> &'static str {
        match self {
            Site::Stacommu => "https://www.stacommu.jp/",
            Site::Theater => "https://www.theater-complex.town/",
        }
    }
    fn name(self) -> &'static str {
        match self {
            Site::Stacommu => "STACOMMU",
            Site::Theater => "THEATER COMPLEX TOWN",
        }
    }
}

/// (site, is an event, id).
fn parse(url: &str) -> Option<(Site, bool, String)> {
    if let Some(c) = rx(r"^https?://www\.stacommu\.jp/(?:en/)?(videos/episodes|live)/([\da-zA-Z]+)").captures(url) {
        return Some((Site::Stacommu, &c[1] == "live", c[2].to_string()));
    }
    let c = rx(r"^https?://(?:www\.)?theater-complex\.town/(?:(?:en|ja)/)?(videos/episodes|ppv|live)/(\w+)").captures(url)?;
    Some((Site::Theater, &c[1] != "videos/episodes", c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    parse(url).is_some()
}

/// A device id for the watch API, stable for this process (yt-dlp keeps a random UUID in its cache).
fn device_id() -> &'static str {
    static ID: OnceLock<String> = OnceLock::new();
    ID.get_or_init(|| {
        use sha2::{Digest, Sha256};
        let seed = format!("{:?}{}", std::time::SystemTime::now(), std::process::id());
        let x: String = Sha256::digest(seed.as_bytes()).iter().take(16).map(|b| format!("{b:02x}")).collect();
        format!("{}-{}-4{}-a{}-{}", &x[0..8], &x[8..12], &x[13..16], &x[17..20], &x[20..32])
    })
}

/// The site's `token` cookie when it is an unexpired JWT (never logged).
fn token(http: &Http, site: Site) -> Option<String> {
    let header = http.cookie_header(site.home())?;
    let tok = header.split(';').find_map(|p| p.trim().strip_prefix("token="))?.to_string();
    let payload: Value = serde_json::from_slice(&base64_decode(tok.split('.').nth(1)?)?).ok()?;
    (jnum(&payload, &["exp"])? as i64 > now_unix()).then_some(tok)
}

/// `name` of an HLS link: its file name up to the first dot.
fn basename_id(u: &str) -> String {
    let path = u.split(['?', '#']).next().unwrap_or(u);
    path.rsplit('/').next().unwrap_or(path).split('.').next().unwrap_or("hls").to_string()
}

/// The stream links of a watch answer, or why there are none.
fn stream_links(watch: &Value, event: bool, signed_in: bool, site: Site) -> Result<Vec<String>> {
    let links: Vec<String> = if event {
        watch["hls"]["urls"].as_array().into_iter().flatten().filter_map(|u| u.as_str()).filter(|u| u.starts_with("http")).map(str::to_string).collect()
    } else {
        jstr(watch, &["protocolHls", "url"]).filter(|u| u.starts_with("http")).into_iter().collect()
    };
    if links.is_empty() {
        let can_watch = watch["canWatch"].as_bool().unwrap_or(false);
        return Err(match (can_watch, signed_in) {
            (false, false) => ExtractError::login(format!("{}: this video is for members; pass --cookies from a signed-in browser (the site's `token` cookie)", site.name())),
            (false, true) => ExtractError::login(format!("{}: this account does not have access to the requested content", site.name())),
            (true, _) => ExtractError::unavailable(format!("{}: no supported formats", site.name())),
        });
    }
    let enc = &watch[if event { "hls" } else { "protocolHls" }];
    if enc["encryptType"].as_i64().unwrap_or(0) != 0 {
        return Err(ExtractError::parse(format!(
            "{}: this stream is encrypted and its key comes only through the RSA-encrypted API, which dx can't call (no RSA support)",
            site.name()
        )));
    }
    Ok(links)
}

fn formats(links: &[String], event: bool) -> Vec<Format> {
    let first = links.first().map(|u| basename_id(u)).unwrap_or_default();
    links
        .iter()
        .map(|u| {
            let mut f = Format::hls(&basename_id(u), u);
            if event && !f.format_id.starts_with(&first) {
                f.preference = Some(-10);
            }
            f
        })
        .collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (site, event, id) = parse(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let path = if event { "events" } else { "videoEpisodes" };
    let mut meta = http.get_json(&format!("{}/{path}/{id}?al=ja", site.api()), &[("CA-CID", "")]).await.unwrap_or(Value::Null);
    if !meta.is_object() && !event {
        if let Ok((_, html)) = http.get_text(url, &[]).await {
            meta = next_data(&html).map(|d| d["props"]["pageProps"]["dehydratedState"]["queries"][0]["state"]["data"].clone()).unwrap_or(Value::Null);
        }
    }
    let tok = token(http, site);
    let auth = tok.as_ref().map(|t| format!("Bearer {t}"));
    let mut headers: Vec<(&str, &str)> = vec![("CA-CID", ""), ("Content-Type", "application/json;charset=utf-8")];
    if let Some(a) = auth.as_deref() {
        headers.push(("Authorization", a));
    }
    let action = if event { "watchArchive" } else { "watch" };
    let watch = http
        .post_json(&format!("{}/{path}/{id}:{action}", site.api()), &json!({"deviceId": device_id(), "method": 1}), &headers)
        .await?;
    let links = stream_links(&watch, event, tok.is_some(), site)?;
    let ts = jnum(&meta, &[if event { "startTime" } else { "watchStartTime" }]).map(|t| t as i64).filter(|t| *t > 0);
    let casts: Vec<String> = meta["casts"].as_array().into_iter().flatten().filter_map(|c| jstr(c, &["displayName"])).collect();
    Ok(Extracted::Video(Media {
        title: jstr(&meta, &["displayName"]).unwrap_or_else(|| id.clone()),
        id,
        extractor: match (site, event) {
            (Site::Stacommu, false) => "StacommuVOD",
            (Site::Stacommu, true) => "StacommuLive",
            (Site::Theater, false) => "theatercomplextown:vod",
            (Site::Theater, true) => "theatercomplextown:ppv",
        }
        .into(),
        webpage_url: url.into(),
        description: jstr(&meta, &["description"]),
        thumbnail: jstr(&meta, &["keyVisualUrl"]).filter(|t| t.starts_with("http")),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jnum(&meta, &["duration"]),
        uploader: Some(casts.join(", ")).filter(|c| !c.is_empty()),
        formats: formats(&links, event),
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(parse("https://www.stacommu.jp/videos/episodes/aXcVKjHyAENEjard61soZZ"), Some((Site::Stacommu, false, "aXcVKjHyAENEjard61soZZ".into())));
        assert_eq!(parse("https://www.stacommu.jp/en/live/d2FJ3zLnndegZJCAEzGM3m"), Some((Site::Stacommu, true, "d2FJ3zLnndegZJCAEzGM3m".into())));
        assert_eq!(parse("https://www.theater-complex.town/ja/videos/episodes/hoxqidYNoAn7bP92DN6p78"), Some((Site::Theater, false, "hoxqidYNoAn7bP92DN6p78".into())));
        assert_eq!(parse("https://www.theater-complex.town/en/ppv/wytW3X7khrjJBUpKuV3jen"), Some((Site::Theater, true, "wytW3X7khrjJBUpKuV3jen".into())));
        assert_eq!(parse("https://www.theater-complex.town/en/live/79akNM7bJeD5Fi9EP39aDp").map(|p| p.1), Some(true));
        assert!(!matches("https://www.stacommu.jp/en/"));
        assert_eq!(device_id().len(), 36);
    }

    #[test]
    fn watch_answers() {
        let free = json!({"canWatch":true,"protocolHls":{"url":"https://vod.stacommu.jp/8g/8f8d.m3u8","encryptType":0,"key":"","iv":""}});
        assert_eq!(stream_links(&free, false, false, Site::Stacommu).unwrap(), vec!["https://vod.stacommu.jp/8g/8f8d.m3u8"]);
        let paid = json!({"canWatch":false,"reason":1,"hls":null});
        assert_eq!(stream_links(&paid, true, false, Site::Stacommu).unwrap_err().code, "LOGIN_REQUIRED");
        let enc = json!({"canWatch":true,"protocolHls":{"url":"https://a/b.m3u8","encryptType":1,"key":"x"}});
        assert_eq!(stream_links(&enc, false, true, Site::Theater).unwrap_err().code, "EXTRACT_FAILED");
        let links = vec!["https://a/abc.m3u8".to_string(), "https://a/abc_720.m3u8".into(), "https://a/zzz.m3u8?x".into()];
        let f = formats(&links, true);
        assert_eq!(f.iter().map(|f| f.format_id.as_str()).collect::<Vec<_>>(), vec!["abc", "abc_720", "zzz"]);
        assert_eq!((f[1].preference, f[2].preference), (None, Some(-10)));
    }
}
