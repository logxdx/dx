//! eBay: an item's video (`ebay.com/itm/<id>`, HLS/DASH from the page's `"video"` JSON) and eBay Live events
//! (`ebay.com/ebaylive/events/<id>`): the replay of a past event, or the live HLS through the event's Shoplive config.

use super::common::{clean_html, js_after};
use crate::extract::util::{date_from_unix, html_title, jstr, ju64, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use regex::Regex;

#[derive(Debug, PartialEq)]
enum Kind {
    Item(String),
    Live(String),
}

fn kind(url: &str) -> Option<Kind> {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^https?://(?:www\.)?ebay\.com/(?:itm/(?:[^/?#]+/)?(\d+)|ebaylive/events/(\w+))").unwrap());
    let c = re.captures(url)?;
    match (c.get(1), c.get(2)) {
        (Some(m), _) => Some(Kind::Item(m.as_str().into())),
        (_, Some(m)) => Some(Kind::Live(m.as_str().into())),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn page_error(e: ExtractError) -> ExtractError {
    // A 403, or eBay Live's queue-it waiting room (a redirect loop without its JavaScript).
    if e.code == "HTTP_FORBIDDEN" || e.message.contains("queue-it.net") {
        ExtractError::blocked("ebay.com")
    } else {
        e
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Item(id) => item(http, url, &id).await,
        Kind::Live(id) => live(http, url, &id).await,
    }
}

async fn item(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let (_, page) = http.get_text(url, &[]).await.map_err(page_error)?;
    if page.contains("Pardon Our Interruption") || page.contains("/splashui/challenge") {
        return Err(ExtractError::blocked("ebay.com"));
    }
    let video = js_after(&page, r#""video"\s*:"#).ok_or_else(|| ExtractError::unavailable(format!("eBay: item {id} has no video")))?;
    let mut formats = Vec::new();
    for (k, u) in video["playlistMap"].as_object().into_iter().flatten() {
        let Some(u) = u.as_str() else { continue };
        match k.as_str() {
            "HLS" => formats.push(Format::hls("hls", u)),
            "DASH" => formats.push(Format::dash("dash", u)),
            _ => {}
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable(format!("eBay: item {id} has no playable video")));
    }
    let title = html_title(&page).map(|t| t.trim_end_matches(" | eBay").to_string()).unwrap_or_else(|| id.into());
    Ok(Extracted::Video(Media {
        id: id.into(),
        title,
        extractor: "ebay".into(),
        webpage_url: url.into(),
        thumbnail: jstr(&video, &["thumbnailUrl"]).or_else(|| jstr(&video, &["thumbnail", "URL"])),
        formats,
        ..Default::default()
    }))
}

async fn live(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let (_, page) = http.get_text(url, &[]).await.map_err(page_error)?;
    let apollo = js_after(&page, r"window\.__APOLLO_DATA__\s*=").ok_or_else(|| {
        if page.contains("queue-it") || page.contains("queueit") {
            ExtractError::blocked("ebay.com")
        } else {
            ExtractError::parse("eBay Live: no Apollo data in the page")
        }
    })?;
    let ev = &apollo[format!("LiveEvent:{id}").as_str()];
    if ev.is_null() {
        return Err(ExtractError::unavailable(format!("eBay Live: event {id} not found")));
    }
    let state = jstr(ev, &["state"]).unwrap_or_default();
    let start = jstr(ev, &["startTime"]).and_then(|t| unix_from_iso(&t));
    let m3u8 = match state.as_str() {
        "UPCOMING" => {
            return Err(ExtractError::unavailable(match start {
                Some(t) => format!("eBay Live: this event starts at {} (UTC date {})", t, date_from_unix(t)),
                None => "eBay Live: this event has not started".into(),
            }))
        }
        "RECORDED" => jstr(ev, &["replay", "replayUrl"]).ok_or_else(|| ExtractError::unavailable("eBay Live: no replay for this event"))?,
        _ => {
            let ctx = js_after(&page, r"window\.__APP_CONTEXT__\s*=").unwrap_or_default();
            let key = jstr(&ctx, &["shoplive", "accessKey"]).ok_or_else(|| ExtractError::parse("eBay Live: no Shoplive access key"))?;
            let vendor = jstr(ev, &["vendorEventId"]).ok_or_else(|| ExtractError::parse("eBay Live: no vendor event id"))?;
            let cfg = http.get_json(&format!("https://config.shoplive.cloud/{key}/{vendor}.json"), &[]).await?;
            jstr(&cfg, &["liveUrl"]).ok_or_else(|| ExtractError::unavailable("eBay Live: the event is not streaming"))?
        }
    };
    let host = jstr(ev, &["hosts", "0", "__ref"]);
    let refd = |key: &Option<String>, field: &str| -> Option<String> { key.as_ref().and_then(|k| jstr(&apollo[k.as_str()], &[field])) };
    let thumb_key = jstr(ev, &["previewImage", "__ref"]);
    let tags: Vec<String> = ev["tags"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| jstr(t, &["__ref"]))
        .filter_map(|k| jstr(&apollo[k.as_str()], &["name"]))
        .map(|n| clean_html(&n))
        .collect();
    Ok(Extracted::Video(Media {
        id: id.into(),
        title: jstr(ev, &["title"]).map(|t| clean_html(&t)).unwrap_or_else(|| id.into()),
        extractor: "ebay:live".into(),
        webpage_url: url.into(),
        description: jstr(ev, &["description"]).map(|d| clean_html(&d)).filter(|d| !d.is_empty()),
        view_count: ju64(ev, &["watchedCount"]),
        is_live: Some(state == "LIVE"),
        timestamp: start,
        upload_date: start.map(date_from_unix),
        uploader_id: host.as_deref().map(|h| h.trim_start_matches("User:").to_string()),
        uploader: refd(&host, "userAccountName"),
        thumbnail: refd(&thumb_key, "url"),
        tags,
        formats: vec![Format::hls("hls", &m3u8)],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds() {
        assert_eq!(kind("https://www.ebay.com/itm/194509326719"), Some(Kind::Item("194509326719".into())));
        assert_eq!(kind("https://www.ebay.com/ebaylive/events/ogmQWaWY9FlJDV0e/stream"), Some(Kind::Live("ogmQWaWY9FlJDV0e".into())));
        assert_eq!(kind("https://www.ebay.com/ebaylive/events/ogmQWaWY9FlJDV0e"), Some(Kind::Live("ogmQWaWY9FlJDV0e".into())));
        assert_eq!(kind("https://www.ebay.com/sch/i.html?_nkw=x"), None);
    }
}
