//! HRTi (Croatian Radiotelevision's video on demand): a video (`hrti.hrt.hr/[#/]video/show/<id>/<slug>`) and a category
//! (`hrti.hrt.hr/[#/]video/list/category/<id>/<slug>`) through the HRTi client API that yt-dlp reverse-engineered:
//! a session from `config/identify`, then the catalogue's search resource. Every stream link carries the account's
//! secure-streaming token, which only a username/password login gives (yt-dlp has no cookie route either), so a
//! video answers LOGIN_REQUIRED; categories list their videos. HRTi programmes are also limited to Croatia.

use super::common::captures;
use crate::extract::util::jstr;
use crate::extract::{Entry, ExtractError, Extracted, Http, Playlist, Result};
use serde_json::{json, Value};

const VIDEO: &str = r"^https?://hrti\.hrt\.hr/(?:#/)?video/show/([0-9]+)(?:/([^/?#]+))?";
const CATEGORY: &str = r"^https?://hrti\.hrt\.hr/(?:#/)?video/list/category/([0-9]+)(?:/([^/?#]+))?";
const API: &str = "http://clientapi.hrt.hr/client_api.php/config/identify/format/json";
const APP: &str = "all_in_one";

pub fn matches(url: &str) -> bool {
    captures(VIDEO, url).is_some() || captures(CATEGORY, url).is_some()
}

/// The catalogue's search resource for a new session (yt-dlp's `_initialize_pre_login`).
async fn search_url(http: &Http) -> Result<String> {
    let down = |e: ExtractError| match e.code {
        "NETWORK" => ExtractError::unavailable("HRTi: its client API (clientapi.hrt.hr) no longer answers; the new HRTi app is not supported yet"),
        _ => e,
    };
    let uuid = http.post_json(API, &json!({"application_publication_id": APP}), &[]).await.map_err(down)?;
    let uuid = jstr(&uuid, &["uuid"]).ok_or_else(|| ExtractError::parse("HRTi: no session id"))?;
    let body = json!({"uuid": uuid, "application_publication_id": APP, "application_version": "1.1"}).to_string();
    let r = http
        .client()
        .put(API)
        .header("User-Agent", &http.user_agent)
        .header("Content-Type", "application/json")
        .body(body)
        .send()
        .await
        .map_err(|e| ExtractError::new("NETWORK", format!("HRTi: {e}")))?;
    let res: Value = r.json().await.map_err(|e| ExtractError::parse(format!("HRTi: session not JSON ({e})")))?;
    let uri = jstr(&res, &["modules", "vod_catalog", "resources", "search", "uri"]).ok_or_else(|| ExtractError::parse("HRTi: no catalogue link"))?;
    Ok(fill(&uri))
}

fn fill(uri: &str) -> String {
    uri.replace("{language}", "hr").replace("{application_id}", APP)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(c) = captures(CATEGORY, url) {
        let id = c[1].clone().unwrap_or_default();
        let display = c[2].clone().unwrap_or_else(|| id.clone());
        let search = search_url(http).await?;
        let d = http.get_json(&format!("{search}/category_id/{id}/format/json"), &[]).await?;
        let ids: Vec<String> = match d["video_listings"][0]["alternatives"][0]["list"].as_array() {
            Some(l) => l.iter().filter_map(|v| jstr(v, &[])).collect(),
            None => d["videos"].as_array().into_iter().flatten().filter_map(|v| jstr(v, &["id"])).collect(),
        };
        let entries = ids
            .into_iter()
            .map(|v| Entry { url: format!("https://hrti.hrt.hr/video/show/{v}/"), id: Some(v), ..Default::default() })
            .collect();
        return Ok(Extracted::Playlist(Playlist { id, title: display, extractor: "HRTiPlaylist".into(), webpage_url: url.into(), uploader: None, entries }));
    }
    if captures(VIDEO, url).is_none() {
        return Err(ExtractError::unsupported(url));
    }
    // The stream link is `movie.url` with the account's token in place of `{TOKEN}`; dx has no HRTi login.
    Err(ExtractError::login("HRTi: videos play only for signed-in HRTi accounts (username/password login), which dx doesn't support"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        let v = captures(VIDEO, "https://hrti.hrt.hr/#/video/show/2181385/republika-dokumentarna-serija-16-hd").unwrap();
        assert_eq!((v[1].as_deref(), v[2].as_deref()), (Some("2181385"), Some("republika-dokumentarna-serija-16-hd")));
        assert!(matches("https://hrti.hrt.hr/#/video/show/2181385/"));
        assert!(matches("https://hrti.hrt.hr/video/show/3873068/cuvar-dvorca-dramska-serija-14"));
        assert_eq!(captures(CATEGORY, "https://hrti.hrt.hr/#/video/list/category/212/ekumena").unwrap()[1].as_deref(), Some("212"));
        assert!(matches("https://hrti.hrt.hr/video/list/category/212/ekumena"));
        assert!(!matches("https://hrti.hrt.hr/"));
        assert_eq!(fill("https://x/{language}/{application_id}/search"), "https://x/hr/all_in_one/search");
    }
}
