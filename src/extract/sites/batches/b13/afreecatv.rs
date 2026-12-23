//! SOOP (formerly AfreecaTV) pages other than single VODs (those are `sites/soop.rs`): live broadcasts
//! (`play.sooplive.com/<bj>[/<bno>]`: the live API's access token, then the HLS master of the first CDN that answers),
//! a station's VOD lists (`sooplive.com/station/<bj>/vod[/<kind>]`, paged through the channel API) and catch stories
//! (`vod.sooplive.com/player/<n>/catchstory`: its short catch clips, each an HLS stream). Subscriber-only and
//! password-protected broadcasts answer LOGIN_REQUIRED (dx has no `--video-password`).

use super::common::{cap, item_link, split_item};
use crate::extract::util::{abs_url, enc, jnum, jstr, url_join};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;

const LIVE_API: &str = "https://live.sooplive.com/afreeca/player_live_api.php";
/// CDNs that serve web players, tried after the one the live API names.
const WORKING_CDNS: [&str; 7] = ["gcp_cdn", "gs_cdn_mobile_web", "gs_cdn_pc_web", "lg_cdn_pc_web", "lg_cdn_mobile_web", "azure_cdn", "aws_cf"];
const BAD_CDNS: [&str; 5] = ["gs_cdn", "gs_cdn_chromecast", "lg_cdn_chromecast", "gs_cdn_pc_app", "kt_cdn"];

enum Kind {
    CatchStory(String),
    Live(String, Option<String>),
    User(String, String),
}

fn kind(url: &str) -> Option<Kind> {
    let url = split_item(url).0;
    if let Some(id) = cap(r"^https?://vod\.sooplive\.com/player/(\d+)/catchstory", &url, "") {
        return Some(Kind::CatchStory(id));
    }
    if let Some(c) = crate::extract::util::regex_cached(r"^https?://play\.sooplive\.com/([^/?#]+)(?:/(\d+))?").ok()?.captures(&url) {
        return Some(Kind::Live(c[1].to_string(), c.get(2).map(|m| m.as_str().to_string())));
    }
    let c = crate::extract::util::regex_cached(r"^https?://(?:www\.)?sooplive\.com/station/([^/?#]+)/vod/?([^/?#]+)?").ok()?.captures(&url)?;
    Some(Kind::User(c[1].to_string(), c.get(2).map(|m| m.as_str().to_string()).unwrap_or_else(|| "all".into())))
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn num(v: &Value, k: &str) -> Option<String> {
    match &v[k] {
        Value::Number(n) => Some(n.to_string()),
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        _ => None,
    }
}

/// The catch clips of a catch story: (file key, HLS link, title, duration in seconds).
fn catch_clips(data: &Value) -> Vec<(String, String, Option<String>, Option<f64>)> {
    let mut out = Vec::new();
    for story in data["data"].as_array().into_iter().flatten().filter(|s| jstr(s, &["story_type"]).as_deref() == Some("catch")) {
        for c in story["catch_list"].as_array().into_iter().flatten() {
            let f = &c["files"][0];
            let (Some(key), Some(link)) = (jstr(f, &["file_info_key"]), jstr(f, &["file"]).filter(|u| u.starts_with("http"))) else { continue };
            out.push((key, link, jstr(c, &["title"]), jnum(f, &["duration"]).map(|d| d / 1000.0)));
        }
    }
    out
}

async fn catch_story(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let page = format!("https://vod.sooplive.com/player/{id}/catchstory");
    let api = format!("https://api.m.sooplive.com/catchstory/a/view?aStoryListIdx=&nStoryIdx={id}");
    let text = http.post_form(&api, &[], &[("Referer", &page)]).await?;
    let data: Value = serde_json::from_str(&text).map_err(|e| ExtractError::parse(format!("SOOP: not JSON ({e})")))?;
    let clips = catch_clips(&data);
    if let Some(key) = split_item(url).1 {
        let (k, link, title, duration) = clips.into_iter().find(|c| c.0 == key).ok_or_else(|| ExtractError::unavailable(format!("SOOP: no clip {key} in catch story {id}")))?;
        return Ok(Extracted::Video(Media {
            title: title.unwrap_or_else(|| k.clone()),
            id: k.clone(),
            extractor: "soop:catchstory".into(),
            webpage_url: item_link(&page, &k),
            duration,
            formats: vec![Format::hls("hls", &link)],
            ..Default::default()
        }));
    }
    if clips.is_empty() {
        return Err(ExtractError::unavailable(format!("SOOP: catch story {id} has no clips")));
    }
    Ok(Extracted::Playlist(Playlist {
        id: id.to_string(),
        title: id.to_string(),
        extractor: "soop:catchstory".into(),
        webpage_url: page.clone(),
        uploader: None,
        entries: clips.into_iter().map(|(k, _, title, duration)| Entry { url: item_link(&page, &k), id: Some(k), title, duration, uploader: None }).collect(),
    }))
}

async fn live_api(http: &Http, form: &[(&str, &str)]) -> Result<Value> {
    let text = http.post_form(LIVE_API, form, &[("Referer", "https://play.sooplive.com/")]).await?;
    let v: Value = serde_json::from_str(&text).map_err(|e| ExtractError::parse(format!("SOOP live API: not JSON ({e})")))?;
    Ok(v["CHANNEL"].clone())
}

/// The CDNs to try: the live API's own first (unless known bad), then the ones that serve web players.
fn cdn_order(api_cdn: Option<&str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for c in api_cdn.into_iter().filter(|c| !BAD_CDNS.contains(c)).chain(WORKING_CDNS) {
        if !out.iter().any(|x| x == c) {
            out.push(c.to_string());
        }
    }
    out
}

async fn live(http: &Http, url: &str, bj: &str, bno: Option<String>) -> Result<Extracted> {
    let ch = live_api(http, &[("bid", bj)]).await?;
    let bj = jstr(&ch, &["BJID"]).unwrap_or_else(|| bj.to_string());
    let bno = num(&ch, "BNO").or(bno);
    let Some(bno) = bno else {
        return Err(match jnum(&ch, &["RESULT"]).map(|r| r as i64) {
            Some(0) => ExtractError::unavailable(format!("SOOP: {bj} is not live")),
            Some(-6) => ExtractError::login("SOOP: this channel is streaming for subscribers only (pass --cookies)"),
            _ => ExtractError::parse("SOOP: no broadcast number"),
        });
    };
    if jstr(&ch, &["BPWD"]).as_deref() == Some("Y") {
        return Err(ExtractError::login("SOOP: this broadcast is protected by a password, which dx can't send (no --video-password)"));
    }
    let token = live_api(http, &[("bno", &bno), ("stream_type", "common"), ("type", "aid"), ("quality", "master")]).await?;
    let Some(aid) = jstr(&token, &["AID"]) else {
        return Err(match jnum(&token, &["RESULT"]).map(|r| r as i64) {
            Some(0) => ExtractError::unavailable("SOOP: this broadcast has ended"),
            Some(-6) => ExtractError::login("SOOP: this broadcast is for subscribers only (pass --cookies)"),
            _ => ExtractError::parse("SOOP: no access token for the stream"),
        });
    };
    let base = jstr(&ch, &["RMD"]).unwrap_or_else(|| "https://livestream-manager.sooplive.com".into());
    let assign = url_join(&format!("{}/", base.trim_end_matches('/')), "broad_stream_assign.html");
    let mut master = None;
    for cdn in cdn_order(jstr(&ch, &["CDN"]).as_deref()) {
        let q = format!("{assign}?return_type={}&broad_key={}", enc(&cdn), enc(&format!("{bno}-common-master-hls")));
        let Ok(v) = http.get_json(&q, &[]).await else { continue };
        let Some(view) = jstr(&v, &["view_url"]).filter(|u| u.starts_with("http")) else { continue };
        let m3u8 = format!("{view}{}aid={}", if view.contains('?') { '&' } else { '?' }, enc(&aid));
        // The first CDN whose playlist answers.
        if http.get_text(&m3u8, &[("Referer", "https://play.sooplive.com/")]).await.is_ok() {
            master = Some(m3u8);
            break;
        }
    }
    let master = master.ok_or_else(|| ExtractError::unavailable("SOOP: no CDN served this broadcast"))?;
    let station = http.get_json(&format!("https://st.sooplive.com/api/get_station_status.php?szBjId={}", enc(&bj)), &[]).await.ok();
    let title = jstr(&ch, &["TITLE"]).or_else(|| station.as_ref().and_then(|s| jstr(s, &["station_title"]))).unwrap_or_else(|| bno.clone());
    Ok(Extracted::Video(Media {
        id: bno.clone(),
        title,
        extractor: "soop:live".into(),
        webpage_url: format!("https://play.sooplive.com/{bj}/{bno}"),
        uploader: jstr(&ch, &["BJNICK"]),
        uploader_id: Some(bj.clone()),
        is_live: Some(true),
        formats: vec![Format::hls("hls", &master).header("Referer", "https://play.sooplive.com/")],
        http_headers: [("Referer".to_string(), url.to_string())].into(),
        ..Default::default()
    }))
}

async fn user(http: &Http, bj: &str, kind: &str) -> Result<Extracted> {
    let mut entries = Vec::new();
    let mut last = 1u64;
    let mut page = 1u64;
    while page <= last.min(1000) {
        let api = format!("https://chapi.sooplive.com/api/{}/vods/{}?page={page}&per_page=60&orderby=reg_date", enc(bj), enc(kind));
        let v = http.get_json(&api, &[]).await?;
        last = v["meta"]["last_page"].as_u64().unwrap_or(page);
        let items = v["data"].as_array().cloned().unwrap_or_default();
        if items.is_empty() {
            break;
        }
        for it in items {
            let Some(no) = num(&it, "title_no") else { continue };
            entries.push(Entry {
                url: format!("https://vod.sooplive.com/player/{no}"),
                id: Some(no),
                title: jstr(&it, &["title_name"]),
                duration: jnum(&it, &["ucc", "total_file_duration"]).map(|d| d / 1000.0),
                uploader: jstr(&it, &["user_nick"]),
            });
        }
        page += 1;
    }
    Ok(Extracted::Playlist(Playlist {
        id: bj.to_string(),
        title: format!("{bj} - {kind}"),
        extractor: "soop:user".into(),
        webpage_url: abs_url(&format!("https://www.sooplive.com/station/{bj}/vod/{kind}")),
        uploader: None,
        entries,
    }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::CatchStory(id) => catch_story(http, url, &id).await,
        Kind::Live(bj, bno) => live(http, url, &bj, bno).await,
        Kind::User(bj, kind) => user(http, &bj, &kind).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn k(url: &str) -> Option<String> {
        kind(url).map(|k| match k {
            Kind::CatchStory(i) => format!("catch {i}"),
            Kind::Live(b, n) => format!("live {b} {}", n.unwrap_or_default()),
            Kind::User(b, t) => format!("user {b} {t}"),
        })
    }

    #[test]
    fn kinds() {
        assert_eq!(k("https://vod.sooplive.com/player/103247/catchstory").as_deref(), Some("catch 103247"));
        assert_eq!(k("https://play.sooplive.com/pyh3646/237852185").as_deref(), Some("live pyh3646 237852185"));
        assert_eq!(k("https://play.sooplive.com/pyh3646").as_deref(), Some("live pyh3646 "));
        assert_eq!(k("https://www.sooplive.com/station/devil0108/vod/review").as_deref(), Some("user devil0108 review"));
        assert_eq!(k("https://www.sooplive.com/station/devil0108/vod").as_deref(), Some("user devil0108 all"));
        // Single VODs belong to sites/soop.rs.
        assert!(k("https://vod.sooplive.com/player/192805325").is_none());
        assert!(k("https://vod.sooplive.com/PLAYER/STATION/20515605").is_none());
        assert!(k("https://www.sooplive.com/station/devil0108").is_none());
    }

    #[test]
    fn clips_and_cdns() {
        let d = json!({"data": [{"story_type": "catch", "catch_list": [{"title": "T", "files": [{"file_info_key": "k1", "file": "https://v/a.m3u8", "duration": 16000}]}]}, {"story_type": "other"}]});
        let c = catch_clips(&d);
        assert_eq!(c, vec![("k1".to_string(), "https://v/a.m3u8".to_string(), Some("T".to_string()), Some(16.0))]);
        assert_eq!(cdn_order(Some("gs_cdn"))[0], "gcp_cdn");
        assert_eq!(cdn_order(Some("my_cdn"))[0], "my_cdn");
        assert_eq!(cdn_order(Some("aws_cf")).len(), 7);
    }
}
