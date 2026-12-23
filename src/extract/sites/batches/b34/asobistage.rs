//! ASOBISTAGE (`asobistage.asobistore.jp/event/<event>/{archive,player}/<slug>`): the event's archive or broadcast
//! list names its channels; each channel that is free (rights type 6) or covered by a ticket the signed-in account
//! (`--cookies`) owns gives an HLS through the Channel Corporation (survapi) API, under a token from ASOBISTAGE's API.
//! The API answers only Japanese networks (CloudFront 403 elsewhere): GEO_BLOCKED.

use super::common::{media, next_data, rx};
use crate::extract::util::jstr;
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;
use std::collections::HashSet;

const API: &str = "https://asobistage-api.asobistore.jp";

fn parts(url: &str) -> Option<(String, String, String)> {
    let c = rx(r"^https?://asobistage\.asobistore\.jp/event/(\w+)/(archive|player)/(\w+)(?:[?#]|$)").captures(url)?;
    Some((c[1].to_string(), c[2].to_string(), c[3].to_string()))
}

pub fn matches(url: &str) -> bool {
    parts(url).is_some()
}

/// The channels of the broadcast `slug` (the placeholder channel `00000` left out).
fn channels(list: &Value, key: &str, slug: &str) -> Vec<Value> {
    list[key]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|b| b["broadcast_slug"].as_str() == Some(slug))
        .flat_map(|b| b["channels"].as_array().cloned().unwrap_or_default())
        .filter(|c| c["chennel_vspf_id"].as_str().is_some_and(|id| id != "00000"))
        .collect()
}

/// The channel id if the channel is free, or one of its tickets is in `owned`.
fn available(channel: &Value, owned: &HashSet<String>) -> Option<String> {
    let id = jstr(channel, &["chennel_vspf_id"])?;
    let rights = channel["viewrights"].as_array().cloned().unwrap_or_default();
    if rights.iter().any(|r| r["rights_type_id"].as_i64() == Some(6)) {
        return Some(id);
    }
    let tickets: Vec<String> = rights
        .iter()
        .flat_map(|r| ["tickets", "serialcodes"].into_iter().flat_map(move |k| r[k].as_array().cloned().unwrap_or_default()))
        .filter_map(|t| jstr(&t, &["digital_product_id"]))
        .collect();
    tickets.iter().any(|t| owned.contains(t)).then_some(id)
}

async fn owned_tickets(http: &Http) -> HashSet<String> {
    let mut out = HashSet::new();
    if !http.has_cookies_for(API) {
        return out;
    }
    for path in ["api/v1/purchase_history/list", "api/v1/serialcode/list"] {
        let Ok((_, r)) = http.get_json_status(&format!("{API}/{path}"), &[]).await else { continue };
        if r["payload"]["error_message"].as_str() == Some("notlogin") || r["error"].as_str() == Some("notlogin") {
            break;
        }
        for v in r["payload"]["value"].as_array().into_iter().flatten() {
            if let Some(id) = jstr(v, &["digital_product_id"]) {
                out.insert(id);
            }
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    parts(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (final_url, page) = http.get_text(url, &[]).await?;
    let (event, ty, slug) = parts(&final_url).or_else(|| parts(url)).ok_or_else(|| ExtractError::unsupported(url))?;
    let video_id = format!("{event}/{ty}/{slug}");
    let key = if ty == "archive" { "archives" } else { "broadcasts" };
    let title = next_data(&page).and_then(|d| jstr(&d, &["props", "pageProps", "eventCMSData", "event_name"]));
    let token = http.get_json(&format!("{API}/api/v1/vspf/token"), &[]).await.map_err(|e| match e.code {
        "HTTP_FORBIDDEN" => ExtractError::new("GEO_BLOCKED", "ASOBISTAGE: the API only answers Japanese networks (try --proxy)"),
        _ => e,
    })?;
    let token = token.as_str().map(str::to_string).unwrap_or_else(|| token.to_string());
    let auth = format!("Bearer {token}");
    let list = http.get_json(&format!("https://asobistage.asobistore.jp/cdn/v101/events/{event}/{key}.json"), &[]).await?;
    let owned = owned_tickets(http).await;
    let mut entries = Vec::new();
    let mut medias: Vec<Media> = Vec::new();
    for ch in channels(&list, key, &slug) {
        let Some(cid) = available(&ch, &owned) else { continue };
        let (m3u8, t) = if key == "archives" {
            let j = http.get_json(&format!("https://survapi.channel.or.jp/proxy/v1/contents/{cid}/get_by_cuid"), &[("Authorization", &auth)]).await.ok().unwrap_or_default();
            (jstr(&j, &["ex_content", "streaming_url"]), jstr(&j, &["ex_content", "title"]))
        } else {
            let j = http.get_json(&format!("https://survapi.channel.or.jp/ex/events/{cid}?embed=channel"), &[("Authorization", &auth)]).await.ok().unwrap_or_default();
            (jstr(&j, &["data", "Channel", "Custom_live_url"]), jstr(&j, &["data", "Name"]))
        };
        let Some(m3u8) = m3u8 else { continue };
        let mut m = media("AsobiStage", &cid, &t.unwrap_or_else(|| cid.clone()), url);
        m.formats = vec![Format::hls("hls", &m3u8)];
        m.is_live = Some(key == "broadcasts");
        entries.push(Entry { url: format!("{url}#dx-item={cid}"), id: Some(cid), title: Some(m.title.clone()), ..Default::default() });
        medias.push(m);
    }
    if medias.is_empty() {
        return Err(ExtractError::login("ASOBISTAGE: no channel you can watch (sign in as a ticket holder with --cookies)"));
    }
    // A link to one channel of the page (`#dx-item=<id>`), or a page with a single channel: that video.
    if let Some(want) = url.split_once("#dx-item=").map(|x| x.1) {
        if let Some(m) = medias.into_iter().find(|m| m.id == want) {
            return Ok(Extracted::Video(m));
        }
        return Err(ExtractError::unavailable("ASOBISTAGE: no such channel"));
    }
    if medias.len() == 1 {
        let mut m = medias.remove(0);
        m.playlist = title.clone();
        m.playlist_id = Some(video_id);
        return Ok(Extracted::Video(m));
    }
    Ok(Extracted::Playlist(Playlist { id: video_id.clone(), title: title.unwrap_or(video_id), extractor: "AsobiStage".into(), webpage_url: url.into(), uploader: None, entries }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls_and_channels() {
        assert_eq!(parts("https://asobistage.asobistore.jp/event/315passionhour_2022summer/archive/frame"), Some(("315passionhour_2022summer".into(), "archive".into(), "frame".into())));
        assert_eq!(parts("https://asobistage.asobistore.jp/event/ijigenfes_utagassen/player/day1").map(|p| p.1).as_deref(), Some("player"));
        assert!(parts("https://asobistage.asobistore.jp/event/x/goods/y").is_none());
        let list = json!({"archives": [{"broadcast_slug": "frame", "channels": [
            {"chennel_vspf_id": "edff52f2", "viewrights": [{"rights_type_id": 6}]},
            {"chennel_vspf_id": "00000"},
            {"chennel_vspf_id": "aa", "viewrights": [{"rights_type_id": 1, "tickets": [{"digital_product_id": 42}]}]}]}]});
        let ch = channels(&list, "archives", "frame");
        assert_eq!(ch.len(), 2);
        let none = HashSet::new();
        assert_eq!(available(&ch[0], &none).as_deref(), Some("edff52f2"));
        assert_eq!(available(&ch[1], &none), None);
        let owned: HashSet<String> = ["42".to_string()].into_iter().collect();
        assert_eq!(available(&ch[1], &owned).as_deref(), Some("aa"));
    }
}
