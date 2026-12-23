//! NFHS Network (`nfhsnetwork.com/events/<school>/<event id>`): high-school games and events. The event API
//! (`cfunity.nfhsnetwork.com/v2/game_or_event/<id>`) names the publisher and its broadcast or VOD; the `url` endpoint
//! of that broadcast/VOD answers the HLS manifest. Most of the network is for subscribers: a manifest that refuses
//! us is answered LOGIN_REQUIRED.

use super::common::{get_status, re};
use crate::extract::util::{jstr, meta, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;
use std::sync::OnceLock;

const API: &str = "https://cfunity.nfhsnetwork.com/v2";

fn event_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?nfhsnetwork\.com/events/[\w-]+/((?:gam|evt|dd|)?\w{0,10})")
        .captures(url)
        .map(|c| c[1].to_string())
        .filter(|s| !s.is_empty())
}

pub fn matches(url: &str) -> bool {
    event_id(url).is_some()
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

/// A title in the site's own form (`Rockford vs Spring Lake - Girls Varsity Lacrosse 03/27/2021`), for when the
/// event page no longer carries one.
fn composed_title(d: &Value) -> Option<String> {
    let teams: Vec<String> = d["teams"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| jstr(t, &["short_name"]).or_else(|| jstr(t, &["name"])))
        .collect();
    if teams.is_empty() {
        return None;
    }
    let what: Vec<String> = [jstr(d, &["gender"]).map(|g| capitalize(&g)), jstr(d, &["level"]), jstr(d, &["sport"])].into_iter().flatten().collect();
    let date = jstr(d, &["local_start_time"]).filter(|t| t.len() >= 10).map(|t| format!("{}/{}/{}", &t[5..7], &t[8..10], &t[0..4]));
    let mut title = teams.join(" vs ");
    if !what.is_empty() {
        title += &format!(" - {}", what.join(" "));
    }
    if let Some(d) = date {
        title += &format!(" {d}");
    }
    Some(title)
}

fn uploader_page(p: &Value) -> Option<String> {
    let ty = jstr(p, &["type"]).unwrap_or_default();
    let prefix = if ty == "school" {
        "schools"
    } else if ty.contains("association") {
        "associations"
    } else if ty == "publisher" || ty == "affiliate" {
        "affiliates"
    } else {
        "schools"
    };
    Some(format!("https://www.nfhsnetwork.com/{prefix}/{}", jstr(p, &["slug"])?))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = event_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let data = http.get_json(&format!("{API}/game_or_event/{id}"), &[]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("NFHS Network: event not found"),
        _ => e,
    })?;
    let publisher = data["publishers"].as_array().and_then(|a| a.first()).ok_or_else(|| ExtractError::unavailable("NFHS Network: this event has no publisher"))?;
    let first = |k: &str| publisher[k].as_array().and_then(|a| a.first()).cloned();
    let broadcast = first("broadcasts").or_else(|| first("vods")).ok_or_else(|| ExtractError::unavailable("NFHS Network: this event has no broadcast or video"))?;
    let is_live = broadcast["on_air"].as_bool() == Some(true) || broadcast["status"] == "on_air";
    let (kind, key) = if is_live { ("broadcasts", jstr(&broadcast, &["key"])) } else { ("vods", first("vods").and_then(|v| jstr(&v, &["key"]))) };
    let key = key.ok_or_else(|| ExtractError::unavailable("NFHS Network: this event has no video yet"))?;
    let m3u8 = jstr(&http.get_json(&format!("{API}/{kind}/{key}/url"), &[]).await?, &["video_url"])
        .filter(|u| u.starts_with("http"))
        .ok_or_else(|| ExtractError::unavailable("NFHS Network: no stream for this event"))?;
    let (status, _, _) = get_status(http, &m3u8, &[]).await?;
    if matches!(status, 401 | 403) {
        // `payment_required` is a boolean or the string "true".
        let paid = data["payment_required"].as_bool() == Some(true) || data["payment_required"] == "true";
        return Err(if paid {
            ExtractError::login("NFHS Network: this event is for subscribers (try --cookies)")
        } else {
            ExtractError::unavailable(format!("NFHS Network: the stream answered {status}"))
        });
    }
    // The event page's title; pages of finished events may redirect to the school's page instead.
    let page_title = match get_status(http, url, &[]).await {
        Ok((200, final_url, html)) if final_url.contains(&id) => meta(&html, &["og:title"])
            .or_else(|| {
                static H1: OnceLock<regex::Regex> = OnceLock::new();
                re(&H1, r#"<h1 class="sr-hidden">(.*?)</h1>"#).captures(&html).map(|c| c[1].to_string())
            })
            .map(|t| t.split('|').next().unwrap_or("").trim().to_string())
            .filter(|t| !t.is_empty()),
        _ => None,
    };
    let ts = jstr(&data, &["local_start_time"]).and_then(|t| unix_from_iso(&t));
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: page_title.or_else(|| composed_title(&data)).unwrap_or_else(|| id.clone()),
        extractor: "NFHSNetwork".into(),
        webpage_url: url.into(),
        description: jstr(&broadcast, &["description"]).filter(|d| !d.is_empty()),
        uploader: jstr(publisher, &["formatted_name"]).or_else(|| jstr(publisher, &["name"])),
        uploader_id: jstr(publisher, &["publisher_key"]),
        channel_id: uploader_page(publisher),
        timestamp: ts,
        upload_date: jstr(&data, &["local_start_time"]).and_then(|t| crate::extract::util::date_from_iso(&t)),
        is_live: Some(is_live),
        thumbnail: jstr(&data, &["share_image"]),
        formats: vec![Format::hls("hls", &m3u8)],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links_and_titles() {
        assert_eq!(event_id("https://www.nfhsnetwork.com/events/rockford-high-school-rockford-mi/gamcf7e54cfbc").as_deref(), Some("gamcf7e54cfbc"));
        assert_eq!(event_id("https://www.nfhsnetwork.com/events/limon-high-school-limon-co/evt4a30e3726c").as_deref(), Some("evt4a30e3726c"));
        assert_eq!(event_id("https://www.nfhsnetwork.com/events/nfhs-network-special-events/dd8de71d45").as_deref(), Some("dd8de71d45"));
        assert_eq!(event_id("https://www.nfhsnetwork.com/events/wiaa-wi/9aa2f92f82").as_deref(), Some("9aa2f92f82"));
        assert!(!matches("https://www.nfhsnetwork.com/schools/rockford-high-school-rockford-mi"));
        let d = json!({"teams":[{"short_name":"Rockford"},{"short_name":"Spring Lake"}],"gender":"girls","level":"Varsity","sport":"Lacrosse",
            "local_start_time":"2021-03-27T11:30:00.000-04:00"});
        assert_eq!(composed_title(&d).as_deref(), Some("Rockford vs Spring Lake - Girls Varsity Lacrosse 03/27/2021"));
        assert_eq!(uploader_page(&json!({"type":"state_association","slug":"wiaa-wi"})).as_deref(), Some("https://www.nfhsnetwork.com/associations/wiaa-wi"));
    }
}
