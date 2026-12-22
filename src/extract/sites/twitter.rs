//! X / Twitter posts (`x.com/<user>/status/<id>`, `twitter.com/...`, `/i/web/status/<id>`, `.../video/<n>`, the
//! old `/i/cards/tfw/v1/<id>` and `/i/videos/<id>` player links): the web app's GraphQL `TweetResultByRestId` with a
//! guest token, or with the user's session when `--cookies` has one; the public embed (syndication) endpoint as a
//! fallback. A post with several videos is a playlist of them. Also live broadcasts (`/i/broadcasts/<id>`), Spaces
//! (`/i/spaces/<id>`), live events (`/i/events/<id>`) and Amplify videos (`amp.twimg.com/v/<uuid>`), as yt-dlp's
//! Twitter extractors read them.

use crate::extract::util::{date_from_unix, enc, host, html_unescape, jnum, jstr, meta, path_parts, title_from_text};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Thumbnail};
use regex::Regex;
use serde_json::{json, Value};
use std::sync::OnceLock;

const BEARER: &str = "AAAAAAAAAAAAAAAAAAAAANRILgAAAAAAnNwIzUejRCOuH5E6I8xnZz4puTs%3D1Zv7ttfk8LF81IUq16cHjhLTvJu4FA33AGWWjCpTnA";
const GRAPHQL: &str = "https://x.com/i/api/graphql/2ICDjqPd81tulZcYrtpTuQ/TweetResultByRestId";
const GQL_BASE: &str = "https://x.com/i/api/graphql/";
const API_BASE: &str = "https://api.x.com/1.1/";
const ONION: &str = "twitter3e4tixl4xyajtrzo62zg5vztmjuricljdp2c5kshju4avyoid.onion";

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

#[derive(Debug, PartialEq)]
enum Kind {
    Status(String, Option<usize>),
    Amplify(String),
    Broadcast(String),
    Event(String),
    Space(String),
}

fn x_host(url: &str) -> bool {
    let h = host(url);
    matches!(h.as_str(), "x.com" | "twitter.com" | "mobile.twitter.com" | "mobile.x.com" | "fxtwitter.com" | "vxtwitter.com" | "fixupx.com" | ONION)
}

fn kind(url: &str) -> Option<Kind> {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if host(url) == "amp.twimg.com" {
        let p = path_parts(url);
        return match p.as_slice() {
            [v, id] if v == "v" && id.len() == 36 && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') => Some(Kind::Amplify(id.clone())),
            _ => None,
        };
    }
    if !x_host(url) {
        return None;
    }
    let p = path_parts(url);
    let p: Vec<&str> = p.iter().map(String::as_str).collect();
    match p.as_slice() {
        ["i", "cards", "tfw", "v1", id, ..] | ["i", "videos", "tweet", id, ..] | ["i", "videos", id, ..] if digits(id) => {
            return Some(Kind::Status(id.to_string(), None));
        }
        ["i", "broadcasts", id, ..] if !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') => {
            return Some(Kind::Broadcast(id.to_string()));
        }
        ["i", "events", id, ..] if digits(id) => return Some(Kind::Event(id.to_string())),
        ["i", "spaces", id, ..] if id.len() >= 13 && id.bytes().all(|b| b.is_ascii_alphanumeric()) => return Some(Kind::Space(id.to_string())),
        _ => {}
    }
    tweet(url).map(|(id, n)| Kind::Status(id, n))
}

/// The post id and, for `.../video/<n>`, which of its videos (1-based).
fn tweet(url: &str) -> Option<(String, Option<usize>)> {
    if !x_host(url) {
        return None;
    }
    let p = path_parts(url);
    let i = p.iter().position(|s| s == "status" || s == "statuses")?;
    let id = p.get(i + 1).filter(|s| s.chars().all(|c| c.is_ascii_digit()) && !s.is_empty())?.clone();
    let n = match (p.get(i + 2).map(String::as_str), p.get(i + 3)) {
        (Some("video"), Some(n)) => n.parse().ok(),
        _ => None,
    };
    Some((id, n))
}

fn graphql_url(id: &str) -> String {
    let variables = json!({"tweetId": id, "withCommunity": false, "includePromotedContent": false, "withVoice": false});
    let features = json!({
        "creator_subscriptions_tweet_preview_api_enabled": true, "tweetypie_unmention_optimization_enabled": true,
        "responsive_web_edit_tweet_api_enabled": true, "graphql_is_translatable_rweb_tweet_is_translatable_enabled": true,
        "view_counts_everywhere_api_enabled": true, "longform_notetweets_consumption_enabled": true,
        "responsive_web_twitter_article_tweet_consumption_enabled": false, "tweet_awards_web_tipping_enabled": false,
        "freedom_of_speech_not_reach_fetch_enabled": true, "standardized_nudges_misinfo": true,
        "tweet_with_visibility_results_prefer_gql_limited_actions_policy_enabled": true,
        "longform_notetweets_rich_text_read_enabled": true, "longform_notetweets_inline_media_enabled": true,
        "responsive_web_graphql_exclude_directive_enabled": true, "verified_phone_label_enabled": false,
        "responsive_web_media_download_video_enabled": false,
        "responsive_web_graphql_skip_user_profile_image_extensions_enabled": false,
        "responsive_web_graphql_timeline_navigation_enabled": true, "responsive_web_enhance_cards_enabled": false
    });
    let toggles = json!({"withArticleRichContentState": false});
    format!("{GRAPHQL}?variables={}&features={}&fieldToggles={}", enc(&variables.to_string()), enc(&features.to_string()), enc(&toggles.to_string()))
}

fn cookie_value(cookies: &str, name: &str) -> Option<String> {
    cookies.split(';').filter_map(|c| c.trim().split_once('=')).find(|(k, _)| *k == name).map(|(_, v)| v.to_string())
}

/// The web app's API headers: the user's session from `--cookies` (`auth_token` + `ct0`), else a guest token.
async fn auth_headers(http: &Http) -> Result<Vec<(String, String)>> {
    let bearer = format!("Bearer {BEARER}");
    let cookies = http.cookie_header("https://x.com/").unwrap_or_default();
    let (auth, ct0) = (cookie_value(&cookies, "auth_token"), cookie_value(&cookies, "ct0"));
    let mut headers = vec![
        ("Authorization".to_string(), bearer.clone()),
        ("x-twitter-client-language".to_string(), "en".to_string()),
        ("x-twitter-active-user".to_string(), "yes".to_string()),
    ];
    if let (Some(_), Some(ct0)) = (auth, ct0) {
        headers.push(("x-csrf-token".into(), ct0));
        headers.push(("x-twitter-auth-type".into(), "OAuth2Session".into()));
    } else {
        let g = http.post_empty(&format!("{API_BASE}guest/activate.json"), &[("Authorization", &bearer)]).await?;
        let guest = jstr(&g, &["guest_token"]).ok_or_else(|| ExtractError::parse("X gave no guest token"))?;
        headers.push(("x-guest-token".into(), guest));
    }
    Ok(headers)
}

fn as_refs(h: &[(String, String)]) -> Vec<(&str, &str)> {
    h.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect()
}

/// An API answer, with its `errors` turned into the right error.
async fn call_api(http: &Http, url: &str) -> Result<Value> {
    let auth = auth_headers(http).await?;
    let (status, d) = http.get_json_status(url, &as_refs(&auth)).await?;
    let msgs: Vec<String> = d["errors"].as_array().into_iter().flatten().filter_map(|e| jstr(e, &["message"])).collect();
    let msg = msgs.join(", ");
    if msg.to_ascii_lowercase().contains("not authorized") {
        return Err(ExtractError::login(format!("X: {} (pass --cookies with an x.com session)", msg.trim_end_matches('.'))));
    }
    if !msg.is_empty() && !msg.eq_ignore_ascii_case("dependency: unspecified") && d["data"].is_null() {
        return Err(ExtractError::unavailable(format!("X: {msg}")));
    }
    if status >= 400 && msg.is_empty() {
        let code = if status == 404 { "NOT_FOUND" } else { "HTTP_STATUS" };
        return Err(ExtractError::new(code, format!("{url} answered {status}")));
    }
    Ok(d)
}

fn graphql(endpoint: &str, variables: &Value, features: Option<&Value>) -> String {
    let mut u = format!("{GQL_BASE}{endpoint}?variables={}", enc(&variables.to_string()));
    if let Some(f) = features {
        u.push_str(&format!("&features={}", enc(&f.to_string())));
    }
    u
}

/// The HLS playlist of a broadcast's or Space's media key.
async fn stream_source(http: &Http, media_key: &str) -> Result<Option<String>> {
    let s = call_api(http, &format!("{API_BASE}live_video_stream/status/{media_key}")).await?;
    let u = jstr(&s, &["source", "noRedirectPlaybackUrl"]).filter(|u| u.starts_with("http")).or_else(|| jstr(&s, &["source", "location"]).filter(|u| u.starts_with("http")));
    if u.as_deref().is_some_and(|u| u.contains("/live_video_stream/geoblocked/")) {
        return Err(ExtractError::new("GEO_BLOCKED", "X: this broadcast is not available from this location"));
    }
    Ok(u)
}

/// A live broadcast (`/i/broadcasts/<id>`).
async fn broadcast(http: &Http, id: &str) -> Result<Extracted> {
    let d = call_api(http, &graphql("0THBwNgta8LrS-cno61adw/BroadcastQuery", &json!({"id": id}), None)).await?;
    let b = &d["data"]["broadcast"];
    let bid = jstr(b, &["broadcast_id"]);
    let state = jstr(b, &["state"]).unwrap_or_default().to_ascii_lowercase();
    let was_live = matches!(state.as_str(), "canceled" | "ended" | "timedout");
    let Some(bid) = bid.filter(|_| !(was_live && b["available_for_replay"].as_bool() != Some(true))) else {
        return Err(ExtractError::unavailable("X: this broadcast is no longer available"));
    };
    if matches!(state.as_str(), "notstarted" | "prepublished") {
        let when = jnum(b, &["scheduled_start_time"]).map(|ms| format!(" (scheduled for {} UTC)", date_from_unix((ms / 1000.0) as i64)));
        return Err(ExtractError::new("NOT_LIVE", format!("X: this broadcast has not started yet{}", when.unwrap_or_default())));
    }
    let key = jstr(b, &["media_key"]).filter(|k| !k.is_empty()).ok_or_else(|| ExtractError::parse("X: broadcast without a media key"))?;
    let m3u8 = stream_source(http, &key).await?.ok_or_else(|| ExtractError::unavailable("X: the broadcast has no stream"))?;
    let user = &b["user_results"]["result"]["core"];
    let name = jstr(user, &["name"]).filter(|n| !n.is_empty());
    let title = jstr(b, &["status"]).filter(|t| !t.trim().is_empty()).unwrap_or_else(|| match &name {
        Some(n) => format!("{n} - X Broadcast"),
        None => "X Broadcast".into(),
    });
    let ts = jnum(b, &["start_time"]).map(|ms| (ms / 1000.0) as i64);
    let mut f = Format::hls("hls", &m3u8);
    f.width = jnum(b, &["width"]).map(|x| x as u32);
    f.height = jnum(b, &["height"]).map(|x| x as u32);
    Ok(Extracted::Video(Media {
        id: bid.clone(),
        title,
        extractor: "twitter:broadcast".into(),
        webpage_url: format!("https://x.com/i/broadcasts/{id}"),
        uploader: name,
        uploader_id: jstr(user, &["screen_name"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        view_count: jnum(b, &["total_watched"]).map(|x| x as u64),
        thumbnail: ["image_url", "image_url_medium", "image_url_small"].iter().find_map(|k| jstr(b, &[k]).filter(|u| u.starts_with("http"))),
        is_live: Some(state == "running"),
        formats: vec![f],
        ..Default::default()
    }))
}

/// A live event (`/i/events/<id>`): the posts of its timeline, or its broadcast.
async fn event(http: &Http, id: &str) -> Result<Extracted> {
    let d = call_api(http, &format!("{API_BASE}live_event/1/{id}/timeline.json")).await?;
    let objs = &d["twitter_objects"];
    let tweets: Vec<String> = objs["tweets"].as_object().into_iter().flat_map(|m| m.values()).filter_map(|t| jstr(t, &["id_str"])).collect();
    if !tweets.is_empty() {
        let title = jstr(objs, &["live_events", id, "title"]).filter(|t| !t.is_empty()).map(|t| html_unescape(&t));
        return Ok(Extracted::Playlist(Playlist {
            id: id.to_string(),
            title: title.unwrap_or_else(|| format!("X event {id}")),
            extractor: "twitter:event".into(),
            webpage_url: format!("https://x.com/i/events/{id}"),
            uploader: None,
            entries: tweets.into_iter().map(|t| Entry { url: format!("https://x.com/i/web/status/{t}"), id: Some(t), ..Default::default() }).collect(),
        }));
    }
    let bid = objs["broadcasts"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.values())
        .find_map(|b| jstr(b, &["id"]).or_else(|| jstr(b, &["broadcast_id"])))
        .ok_or_else(|| ExtractError::unavailable("X: this event has no posts or broadcast"))?;
    broadcast(http, &bid).await
}

/// A Space (`/i/spaces/<id>`): its recording or live stream.
async fn space(http: &Http, id: &str) -> Result<Extracted> {
    let variables = json!({
        "id": id, "isMetatagsQuery": true, "withDownvotePerspective": false, "withReactionsMetadata": false,
        "withReactionsPerspective": false, "withReplays": true, "withSuperFollowsUserFields": true,
        "withSuperFollowsTweetFields": true,
    });
    let features = json!({
        "dont_mention_me_view_api_enabled": true, "interactive_text_enabled": true,
        "responsive_web_edit_tweet_api_enabled": true, "responsive_web_enhance_cards_enabled": true,
        "responsive_web_uc_gql_enabled": true, "spaces_2022_h2_clipping": true,
        "spaces_2022_h2_spaces_communities": false, "standardized_nudges_misinfo": true,
        "tweet_with_visibility_results_prefer_gql_limited_actions_policy_enabled": false, "vibe_api_enabled": true,
    });
    let d = call_api(http, &graphql("zm3JmUpYWDXIUsf_33-ZrA/AudioSpaceById", &variables, Some(&features))).await?;
    let sp = &d["data"]["audioSpace"];
    let m = &sp["metadata"];
    if !m.is_object() {
        return Err(ExtractError::unavailable("X: Space not found"));
    }
    let state = jstr(m, &["state"]).unwrap_or_default().to_ascii_lowercase();
    if state == "notstarted" {
        return Err(ExtractError::new("NOT_LIVE", "X: this Space has not started yet"));
    }
    let live = state == "running";
    if !live && m["is_space_available_for_replay"].as_bool() != Some(true) {
        return Err(ExtractError::unavailable("X: this Space ended and its replay is off"));
    }
    let key = jstr(m, &["media_key"]).ok_or_else(|| ExtractError::unavailable("X: this Space has no stream"))?;
    let src = stream_source(http, &key).await?.ok_or_else(|| {
        ExtractError::unavailable(if state == "timedout" { "X: this Space ended but is not downloadable yet" } else { "X: this Space has no stream" })
    })?;
    let mut f = Format::hls("hls", &src).header("Referer", "https://twitter.com/");
    if src.contains("audio-space") {
        f = f.audio_only("aac");
        f.ext = "m4a".into();
    }
    let speakers: Vec<String> = sp["participants"]["speakers"].as_array().into_iter().flatten().filter_map(|s| jstr(s, &["display_name"])).collect();
    let creator = &m["creator_results"]["result"];
    let ts = jnum(m, &["created_at"]).map(|ms| (ms / 1000.0) as i64);
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title: jstr(m, &["title"]).filter(|t| !t.is_empty()).unwrap_or_else(|| format!("X Space {id}")),
        extractor: "twitter:spaces".into(),
        webpage_url: format!("https://x.com/i/spaces/{id}"),
        description: Some(format!("Twitter Space participated by {}", if speakers.is_empty() { "nobody yet".to_string() } else { speakers.join(", ") })),
        uploader: jstr(creator, &["core", "name"]).or_else(|| jstr(creator, &["legacy", "name"])),
        uploader_id: jstr(creator, &["core", "screen_name"]).or_else(|| jstr(creator, &["legacy", "screen_name"])),
        thumbnail: jstr(creator, &["avatar", "image_url"]).map(|u| u.replace("_normal", "_400x400")),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        is_live: Some(live),
        http_headers: [("Referer".to_string(), "https://twitter.com/".to_string())].into(),
        formats: vec![f],
        ..Default::default()
    }))
}

/// The renditions a VMAP document lists (`videoVariant` links and the `MediaFile`).
fn vmap_formats(xml: &str) -> Vec<Format> {
    static VAR: OnceLock<Regex> = OnceLock::new();
    static ATTR: OnceLock<Regex> = OnceLock::new();
    static FILE: OnceLock<Regex> = OnceLock::new();
    let var = VAR.get_or_init(|| Regex::new(r"<(?:\w+:)?videoVariant\b[^>]*>").unwrap());
    let attr = ATTR.get_or_init(|| Regex::new(r#"\b(url|bit_rate|bitrate|content_type)="([^"]*)""#).unwrap());
    let file = FILE.get_or_init(|| Regex::new(r"(?s)<MediaFile[^>]*>\s*(?:<!\[CDATA\[)?\s*(.*?)\s*(?:\]\]>)?\s*</MediaFile>").unwrap());
    let mut urls: Vec<(String, Option<f64>)> = Vec::new();
    for tag in var.find_iter(xml) {
        let mut u = None;
        let mut br = None;
        for c in attr.captures_iter(tag.as_str()) {
            match &c[1] {
                "url" => u = url::form_urlencoded::parse(format!("x={}", &c[2]).as_bytes()).next().map(|(_, v)| html_unescape(&v)),
                "bit_rate" | "bitrate" => br = c[2].parse::<f64>().ok(),
                _ => {}
            }
        }
        if let Some(u) = u.filter(|u| u.starts_with("http")) {
            urls.push((u, br));
        }
    }
    if let Some(c) = file.captures(xml) {
        let u = html_unescape(c[1].trim());
        if u.starts_with("http") && !urls.iter().any(|(x, _)| *x == u) {
            urls.push((u, None));
        }
    }
    static RES: OnceLock<Regex> = OnceLock::new();
    let res = RES.get_or_init(|| Regex::new(r"/(\d+)x(\d+)/").unwrap());
    urls.into_iter()
        .map(|(u, br)| {
            if u.contains(".m3u8") {
                return Format::hls("hls", &u);
            }
            let tbr = br.map(|b| b / 1000.0).filter(|b| *b > 0.0);
            let mut f = Format::http(&tbr.map(|t| format!("http-{}", t as u64)).unwrap_or_else(|| "http".into()), &u, "mp4");
            f.tbr = tbr;
            if let Some(c) = res.captures(&u) {
                f.width = c[1].parse().ok();
                f.height = c[2].parse().ok();
            }
            f
        })
        .collect()
}

/// An Amplify video (`amp.twimg.com/v/<uuid>`).
async fn amplify(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let (_, html) = http.get_text(url, &[]).await?;
    let vmap = meta(&html, &["twitter:amplify:vmap"]).ok_or_else(|| ExtractError::unavailable("X: Amplify page without a video"))?;
    let (_, xml) = http.get_text(&vmap, &[]).await?;
    let mut formats = vmap_formats(&xml);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("X: Amplify video without renditions"));
    }
    let dim = |k: &str| meta(&html, &[k]).and_then(|v| v.parse::<u32>().ok());
    if let Some(f) = formats.first_mut() {
        f.width = f.width.or(dim("twitter:player:width"));
        f.height = f.height.or(dim("twitter:player:height"));
    }
    let thumb = meta(&html, &["twitter:image:src"]);
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title: "Twitter Video".into(),
        extractor: "twitter:amplify".into(),
        webpage_url: url.to_string(),
        thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), width: dim("twitter:image:width"), height: dim("twitter:image:height") }).collect(),
        thumbnail: thumb,
        formats,
        ..Default::default()
    }))
}

/// The post as the legacy object (`full_text`, `extended_entities`, ...) with the author's names added.
async fn via_graphql(http: &Http, id: &str) -> Result<Value> {
    let auth = auth_headers(http).await?;
    let d = http.get_json(&graphql_url(id), &as_refs(&auth)).await?;
    let mut r = d.pointer("/data/tweetResult/result").cloned().unwrap_or(Value::Null);
    if jstr(&r, &["__typename"]).as_deref() == Some("TweetWithVisibilityResults") {
        r = r["tweet"].clone();
    }
    match jstr(&r, &["__typename"]).as_deref() {
        Some("TweetUnavailable") | Some("TweetTombstone") => {
            let why = jstr(&r, &["reason"]).or_else(|| jstr(&r, &["tombstone", "text", "text"])).unwrap_or_else(|| "unavailable".into());
            return Err(if why.contains("NSFW") || why.contains("Protected") || why.contains("log in") {
                ExtractError::login(format!("X: {why} (pass --cookies with an x.com session)"))
            } else {
                ExtractError::unavailable(format!("X: {why}"))
            });
        }
        _ => {}
    }
    let mut legacy = r["legacy"].clone();
    if legacy.is_null() {
        let msg = d["errors"].as_array().and_then(|e| e.first()).and_then(|e| jstr(e, &["message"]));
        return Err(ExtractError::unavailable(format!("X: {}", msg.unwrap_or_else(|| "post not found".into()))));
    }
    let user = &r["core"]["user_results"]["result"];
    legacy["_screen_name"] = json!(jstr(user, &["core", "screen_name"]).or_else(|| jstr(user, &["legacy", "screen_name"])));
    legacy["_name"] = json!(jstr(user, &["core", "name"]).or_else(|| jstr(user, &["legacy", "name"])));
    legacy["_views"] = json!(jstr(&r, &["views", "count"]));
    // The card (a broadcast, a Space, an outside player, a unified card's videos), with its binding values as a map.
    let card = &r["card"]["legacy"];
    if card.is_object() {
        let mut values = serde_json::Map::new();
        for b in card["binding_values"].as_array().into_iter().flatten() {
            if let Some(k) = jstr(b, &["key"]) {
                values.insert(k, b["value"].clone());
            }
        }
        legacy["_card"] = json!({"name": card["name"], "url": card["url"], "binding_values": values});
    }
    // A quoted post's videos count as this post's, as in yt-dlp.
    let quoted = &r["quoted_status_result"]["result"];
    let quoted = if quoted["tweet"].is_object() { &quoted["tweet"] } else { quoted };
    legacy["_quoted_media"] = quoted["legacy"]["extended_entities"]["media"].clone();
    Ok(legacy)
}

/// JavaScript's `Number.prototype.toString(36)` for the embed token (`(id / 1e15 * PI).toString(36)` without 0s and dots).
fn syndication_token(id: &str) -> String {
    let x = id.parse::<f64>().unwrap_or(0.0) / 1e15 * std::f64::consts::PI;
    let digits = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let (mut ip, mut frac) = (x.trunc() as u64, x.fract());
    let mut int = Vec::new();
    while ip > 0 {
        int.push(digits[(ip % 36) as usize]);
        ip /= 36;
    }
    int.reverse();
    let mut s = String::from_utf8(int).unwrap_or_default();
    for _ in 0..11 {
        frac *= 36.0;
        let d = frac.trunc() as usize;
        s.push(digits[d.min(35)] as char);
        frac -= d as f64;
    }
    s.replace('0', "")
}

/// The embed endpoint's answer, reshaped like the legacy object.
async fn via_syndication(http: &Http, id: &str) -> Result<Value> {
    let d = http.get_json(&format!("https://cdn.syndication.twimg.com/tweet-result?id={id}&lang=en&token={}", syndication_token(id)), &[]).await?;
    if d.get("mediaDetails").is_none() && d.get("text").is_none() {
        return Err(ExtractError::unavailable("X: post not found"));
    }
    Ok(json!({
        "full_text": d["text"], "created_at": d["created_at"], "favorite_count": d["favorite_count"],
        "extended_entities": {"media": d["mediaDetails"]},
        "_screen_name": d["user"]["screen_name"], "_name": d["user"]["name"], "_card": d["card"],
        "_quoted_media": d["quoted_tweet"]["mediaDetails"],
    }))
}

fn formats_of(media: &Value) -> Vec<Format> {
    static RES: OnceLock<Regex> = OnceLock::new();
    let res = RES.get_or_init(|| Regex::new(r"/(\d+)x(\d+)/").unwrap());
    let mut out = Vec::new();
    for v in media["video_info"]["variants"].as_array().into_iter().flatten() {
        let Some(u) = jstr(v, &["url"]) else { continue };
        match jstr(v, &["content_type"]).as_deref() {
            Some("application/x-mpegURL") => out.push(Format::hls("hls", &u)),
            Some("video/mp4") => {
                let br = jnum(v, &["bitrate"]);
                let mut f = Format::http(&format!("http-{}", br.map(|b| (b / 1000.0) as u64).unwrap_or(0)), &u, "mp4");
                f.tbr = br.map(|b| b / 1000.0);
                if let Some(c) = res.captures(&u) {
                    f.width = c[1].parse().ok();
                    f.height = c[2].parse().ok();
                }
                if jstr(media, &["type"]).as_deref() == Some("animated_gif") {
                    f.acodec = Some("none".into());
                }
                out.push(f);
            }
            _ => {}
        }
    }
    out
}

/// Twitter's `created_at`: "Wed Oct 05 18:40:30 +0000 2022", or ISO from the embed endpoint.
fn created(s: &str) -> Option<i64> {
    if let Some(t) = crate::extract::util::unix_from_iso(s) {
        return Some(t);
    }
    let p: Vec<&str> = s.split_whitespace().collect();
    let months = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let m = months.iter().position(|x| Some(x) == p.get(1))? + 1;
    crate::extract::util::unix_from_iso(&format!("{}-{m:02}-{}T{}Z", p.get(5)?, p.get(2)?, p.get(3)?))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (id, which) = match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Status(id, n) => (id, n),
        Kind::Amplify(id) => return amplify(http, url, &id).await,
        Kind::Broadcast(id) => return broadcast(http, &id).await,
        Kind::Event(id) => return event(http, &id).await,
        Kind::Space(id) => return space(http, &id).await,
    };
    let post = match via_graphql(http, &id).await {
        Ok(p) => p,
        Err(e) if e.code == "LOGIN_REQUIRED" => return Err(e),
        Err(e) => via_syndication(http, &id).await.map_err(|_| e)?,
    };
    let card = &post["_card"];
    let card_name = jstr(card, &["name"]).map(|n| n.rsplit(':').next().unwrap_or("").to_string()).unwrap_or_default();
    let binding = |k: &str| -> Option<String> {
        let o = &card["binding_values"][k];
        let t = jstr(o, &["type"])?.to_ascii_lowercase();
        jstr(o, &[&format!("{t}_value")])
    };
    let unified: Value = if card_name == "unified_card" { binding("unified_card").and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null) } else { Value::Null };
    let unified_media: Vec<Value> = unified["media_entities"].as_object().map(|m| m.values().cloned().collect()).unwrap_or_default();
    let videos: Vec<&Value> = post["extended_entities"]["media"]
        .as_array()
        .into_iter()
        .flatten()
        .chain(post["_quoted_media"].as_array().into_iter().flatten())
        .chain(unified_media.iter())
        .filter(|m| matches!(jstr(m, &["type"]).as_deref(), Some("video" | "animated_gif")))
        .collect();
    if videos.is_empty() {
        // A card that is the post's media.
        let url = match card_name.as_str() {
            "player" => binding("player_url"),
            "broadcast" => binding("broadcast_url"),
            "audiospace" => binding("id").map(|i| format!("https://x.com/i/spaces/{i}")),
            "summary" => binding("card_url"),
            _ => None,
        };
        if let Some(u) = url.filter(|u| u.starts_with("http")) {
            return Ok(Extracted::Url { url: u });
        }
        let vmap = if card_name == "amplify" { binding("amplify_url_vmap") } else { binding("player_stream_url") };
        if let Some(v) = vmap.filter(|u| u.starts_with("http") && !card_name.is_empty() && card_name != "unified_card") {
            let (_, xml) = http.get_text(&v, &[]).await?;
            let formats = vmap_formats(&xml);
            if !formats.is_empty() {
                let text = jstr(&post, &["full_text"]).unwrap_or_default();
                return Ok(Extracted::Video(Media {
                    id: id.clone(),
                    title: title_from_text(&text, 80).unwrap_or_else(|| format!("post {id}")),
                    extractor: "twitter".into(),
                    webpage_url: format!("https://x.com/i/web/status/{id}"),
                    uploader: jstr(&post, &["_name"]),
                    uploader_id: jstr(&post, &["_screen_name"]),
                    duration: binding("content_duration_seconds").and_then(|d| d.parse().ok()),
                    formats,
                    ..Default::default()
                }));
            }
        }
        return Err(ExtractError::unavailable("this post has no video"));
    }
    let screen = jstr(&post, &["_screen_name"]).unwrap_or_else(|| "i".into());
    let name = jstr(&post, &["_name"]);
    // The text without the trailing t.co link to the media itself.
    let text = jstr(&post, &["full_text"]).unwrap_or_default();
    let text = text.rsplit_once(" https://t.co/").map(|(a, _)| a.to_string()).unwrap_or(text);
    let ts = jstr(&post, &["created_at"]).and_then(|c| created(&c));
    let page = format!("https://x.com/{screen}/status/{id}");
    let one = |m: &Value, n: usize| Media {
        id: if videos.len() > 1 { format!("{id}_{n}") } else { id.clone() },
        title: format!(
            "{} - {}",
            name.clone().unwrap_or_else(|| screen.clone()),
            title_from_text(&text, 80).unwrap_or_else(|| format!("post {id}"))
        ),
        extractor: "twitter".into(),
        webpage_url: page.clone(),
        uploader: name.clone(),
        uploader_id: Some(screen.clone()),
        description: (!text.is_empty()).then(|| text.clone()),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jnum(m, &["video_info", "duration_millis"]).map(|ms| ms / 1000.0),
        like_count: jnum(&post, &["favorite_count"]).map(|x| x as u64),
        view_count: jstr(&post, &["_views"]).and_then(|v| v.parse().ok()),
        thumbnail: jstr(m, &["media_url_https"]),
        formats: formats_of(m),
        ..Default::default()
    };
    if let Some(n) = which {
        let m = videos.get(n.saturating_sub(1)).ok_or_else(|| ExtractError::unavailable(format!("this post has no video {n}")))?;
        return Ok(Extracted::Video(one(m, n)));
    }
    if videos.len() == 1 {
        return Ok(Extracted::Video(one(videos[0], 1)));
    }
    Ok(Extracted::Playlist(Playlist {
        id: id.clone(),
        title: title_from_text(&text, 80).unwrap_or_else(|| format!("post {id}")),
        extractor: "twitter".into(),
        webpage_url: page.clone(),
        uploader: name.clone(),
        entries: (1..=videos.len())
            .map(|n| Entry {
                url: format!("{page}/video/{n}"),
                id: Some(format!("{id}_{n}")),
                title: None,
                duration: jnum(videos[n - 1], &["video_info", "duration_millis"]).map(|ms| ms / 1000.0),
                uploader: name.clone(),
            })
            .collect(),
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn posts() {
        assert_eq!(super::tweet("https://x.com/a/status/1577855540407197696"), Some(("1577855540407197696".into(), None)));
        assert_eq!(super::tweet("https://twitter.com/a/status/123/video/2"), Some(("123".into(), Some(2))));
        assert_eq!(super::tweet("https://x.com/i/web/status/123?s=20"), Some(("123".into(), None)));
        assert_eq!(super::tweet("https://x.com/home"), None);
        assert_eq!(super::created("Wed Oct 05 18:40:30 +0000 2022"), Some(1664995230));
    }

    #[test]
    fn other_links() {
        use super::{kind, Kind};
        let st = |id: &str| Some(Kind::Status(id.into(), None));
        assert_eq!(kind("https://twitter.com/i/cards/tfw/v1/560070183650213889"), st("560070183650213889"));
        assert_eq!(kind("https://twitter.com/i/videos/tweet/705235433198714880"), st("705235433198714880"));
        assert_eq!(kind("https://twitter.com/i/videos/752274308186120192"), st("752274308186120192"));
        assert_eq!(kind("https://twitter.com/giphz/status/657991469417025536/photo/1"), st("657991469417025536"));
        assert_eq!(kind(&format!("https://{}/TwitterBlue/status/1484226494708662273", super::ONION)), st("1484226494708662273"));
        assert_eq!(kind("https://amp.twimg.com/v/0ba0c3c7-0af3-4c0a-bed5-7efd1ffa2951"), Some(Kind::Amplify("0ba0c3c7-0af3-4c0a-bed5-7efd1ffa2951".into())));
        assert_eq!(kind("https://x.com/i/broadcasts/1yNGaQLWpejGj"), Some(Kind::Broadcast("1yNGaQLWpejGj".into())));
        assert_eq!(kind("https://x.com/i/events/1910629646300762112"), Some(Kind::Event("1910629646300762112".into())));
        assert_eq!(kind("https://twitter.com/i/spaces/1OwxWwQOPlNxQ"), Some(Kind::Space("1OwxWwQOPlNxQ".into())));
        assert_eq!(kind("https://x.com/i/spaces/short"), None);
        assert_eq!(kind("https://x.com/explore"), None);
    }

    #[test]
    fn vmap() {
        let xml = r#"<vmap:VMAP><tw:videoVariants><tw:videoVariant url="https%3A%2F%2Fv.twimg.com%2Fa%2F640x360%2Fv.mp4" content_type="video/mp4" bit_rate="832000"/>
            <tw:videoVariant url="https%3A%2F%2Fv.twimg.com%2Fa%2Fpl.m3u8" content_type="application/x-mpegURL"/></tw:videoVariants>
            <MediaFile><![CDATA[ https://v.twimg.com/a/640x360/v.mp4 ]]></MediaFile></vmap:VMAP>"#;
        let f = super::vmap_formats(xml);
        assert_eq!(f.len(), 2);
        assert_eq!((f[0].format_id.as_str(), f[0].height, f[1].format_id.as_str()), ("http-832", Some(360), "hls"));
    }
}
