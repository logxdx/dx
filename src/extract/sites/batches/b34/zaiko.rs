//! ZAIKO ticketed streams: an event stream (`zaiko.io/event/<id>/stream/<n>/...`) whose page's `<stream-page>` element
//! names the player page; the player's `<player>` element gives the event status and the live or archive HLS (or a
//! JWT-protected link to it). An e-ticket (`zaiko.io/account/eticket/<ticket>`) lists its streams. Both need the
//! ticket holder's sign-in (`--cookies`); without it ZAIKO sends the login page: LOGIN_REQUIRED.

use super::common::{attrs, media, rx};
use crate::extract::util::{base64_decode, html_unescape, jstr, meta};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Playlist, Result};
use serde_json::{Map, Value};

#[derive(Debug, PartialEq)]
enum Kind {
    Stream(String),
    Ticket(String),
}

fn kind(url: &str) -> Option<Kind> {
    if let Some(c) = rx(r"^https?://(?:[\w-]+\.)?zaiko\.io/event/(\d+)/stream(?:/\d+)+").captures(url) {
        return Some(Kind::Stream(c[1].to_string()));
    }
    let c = rx(r"^https?://(?:www.)?zaiko\.io/account/eticket/([\w=-]{49})").captures(url)?;
    Some(Kind::Ticket(c[1].to_string()))
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// The `:attr` (Vue-bound, JSON) attributes of the first `<name ...>` element.
fn vue_attrs(name: &str, html: &str) -> Option<Map<String, Value>> {
    let tag = rx(&format!(r"(?s)(<{name}[^>]+>)")).find(html)?;
    let mut out = Map::new();
    for (k, v) in attrs(tag.as_str()) {
        if let Some(k) = k.strip_prefix(':') {
            if let Ok(j) = serde_json::from_str::<Value>(&html_unescape(&v)) {
                out.insert(k.to_string(), j);
            }
        }
    }
    Some(out)
}

async fn real_page(http: &Http, url: &str) -> Result<String> {
    let (final_url, page) = http.get_text(url, &[]).await?;
    if final_url.contains("zaiko.io/login") {
        return Err(ExtractError::login("ZAIKO: sign in as the ticket holder (use --cookies)"));
    }
    if final_url.contains("/_buy/") {
        return Err(ExtractError::login("ZAIKO: your account does not have tickets to this event"));
    }
    Ok(page)
}

/// (live?, message, is the message final) for an event status, as yt-dlp's table.
fn status_info(status: &str) -> (bool, &'static str, bool) {
    match status {
        "vod" => (false, "No VOD stream URL was found", false),
        "archiving" => (false, "Event VOD is still being processed", true),
        "deleting" | "deleted" | "error" => (false, "This event has ended", true),
        "disconnected" | "live_to_disconnected" => (false, "Stream has been disconnected", true),
        "live" => (true, "No livestream URL was found", false),
        "waiting" => (false, "Live event has not yet started", true),
        "cancelled" => (false, "Event has been cancelled", true),
        _ => (false, "Unknown event status", false),
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Stream(id) => {
            let page = real_page(http, url).await?;
            let sm = vue_attrs("stream-page", &page).ok_or_else(|| ExtractError::parse("ZAIKO: no stream page data"))?;
            let sm = Value::Object(sm);
            let src = jstr(&sm, &["stream-access", "video_source"]).ok_or_else(|| ExtractError::login("ZAIKO: no access to this stream"))?;
            let (_, player) = http.get_text(&src, &[("Referer", "https://zaiko.io/")]).await?;
            let pm = Value::Object(vue_attrs("player", &player).unwrap_or_default());
            let info = &pm["initial_event_info"];
            let status = jstr(info, &["status"]).unwrap_or_default();
            let (live, msg, expected) = status_info(&status);
            let stream = if info["is_jwt_protected"].as_bool() == Some(true) {
                let u = jstr(info, &["jwt_token_url"]).ok_or_else(|| ExtractError::parse("ZAIKO: no JWT link"))?;
                jstr(&http.get_json(&u, &[]).await?, &["playback_url"])
            } else {
                jstr(info, &["endpoint"]).filter(|u| u.starts_with("http"))
            };
            let Some(stream) = stream else {
                return Err(if status == "waiting" {
                    ExtractError::new("NOT_LIVE", format!("ZAIKO: {msg}"))
                } else if expected {
                    ExtractError::unavailable(format!("ZAIKO: {msg}"))
                } else {
                    ExtractError::parse(format!("ZAIKO: {msg} (status {status:?})"))
                });
            };
            let title = jstr(&sm, &["event", "name"]).unwrap_or_else(|| id.clone());
            let mut m = media("Zaiko", &id, &title, url);
            m.formats = vec![Format::hls("hls", &stream)];
            m.is_live = Some(live);
            m.uploader = jstr(&sm, &["profile", "name"]);
            m.uploader_id = jstr(&sm, &["profile", "id"]);
            m.timestamp = sm["stream"]["start"]["timestamp"].as_i64();
            m.upload_date = m.timestamp.map(crate::extract::util::date_from_unix);
            m.tags = sm["event"]["genres"].as_array().into_iter().flatten().filter_map(|g| g.as_str().filter(|s| !s.is_empty()).map(str::to_string)).collect();
            m.thumbnail = jstr(info, &["poster_url"]);
            if m.thumbnail.is_none() {
                if let Ok((_, ev)) = http.get_text(&format!("https://zaiko.io/event/{id}"), &[]).await {
                    m.thumbnail = meta(&ev, &["og:image"]);
                }
            }
            Ok(Extracted::Video(m))
        }
        Kind::Ticket(t) => {
            let id = base64_decode(&t[1..]).and_then(|b| String::from_utf8(b).ok()).map(|s| s.replace('|', "-")).unwrap_or_else(|| t.clone());
            let page = real_page(http, url).await?;
            let et = Value::Object(vue_attrs("eticket", &page).ok_or_else(|| ExtractError::parse("ZAIKO: no e-ticket data"))?);
            let entries = et["streams"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|s| jstr(s, &["url"]))
                .map(|u| Entry { url: u, ..Default::default() })
                .collect();
            Ok(Extracted::Playlist(Playlist {
                id: id.clone(),
                title: jstr(&et, &["ticket-details", "event_name"]).unwrap_or(id),
                extractor: "ZaikoETicket".into(),
                webpage_url: url.into(),
                uploader: None,
                entries,
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_vue() {
        assert_eq!(kind("https://zaiko.io/event/324868/stream/20571/20571"), Some(Kind::Stream("324868".into())));
        assert_eq!(
            kind("https://zaiko.io/account/eticket/TZjMwMzQ2Y2EzMXwyMDIzMDYwNzEyMTMyNXw1MDViOWU2Mw=="),
            Some(Kind::Ticket("TZjMwMzQ2Y2EzMXwyMDIzMDYwNzEyMTMyNXw1MDViOWU2Mw==".into()))
        );
        assert!(kind("https://zaiko.io/event/324868").is_none());
        let t = "TZjMwMzQ2Y2EzMXwyMDIzMDYwNzEyMTMyNXw1MDViOWU2Mw==";
        let id = base64_decode(&t[1..]).and_then(|b| String::from_utf8(b).ok()).map(|s| s.replace('|', "-"));
        assert_eq!(id.as_deref(), Some("f30346ca31-20230607121325-505b9e63"));
        let h = r#"<stream-page :event="{&quot;name&quot;:&quot;ZAIKO STREAMING TEST&quot;}" :stream-access="{&quot;video_source&quot;:&quot;https://v.zaiko.io/p&quot;}" class="x">"#;
        let a = Value::Object(vue_attrs("stream-page", h).unwrap());
        assert_eq!(jstr(&a, &["event", "name"]).as_deref(), Some("ZAIKO STREAMING TEST"));
        assert_eq!(jstr(&a, &["stream-access", "video_source"]).as_deref(), Some("https://v.zaiko.io/p"));
        assert!(status_info("live").0);
    }
}
