//! X / Twitter posts (`x.com/<user>/status/<id>`, `twitter.com/...`, `/i/web/status/<id>`, `.../video/<n>`): the
//! web app's GraphQL `TweetResultByRestId` with a guest token, or with the user's session when `--cookies` has one;
//! the public embed (syndication) endpoint as a fallback. A post with several videos is a playlist of them.

use crate::extract::util::{date_from_unix, enc, host, jnum, jstr, path_parts, title_from_text};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use regex::Regex;
use serde_json::{json, Value};
use std::sync::OnceLock;

const BEARER: &str = "AAAAAAAAAAAAAAAAAAAAANRILgAAAAAAnNwIzUejRCOuH5E6I8xnZz4puTs%3D1Zv7ttfk8LF81IUq16cHjhLTvJu4FA33AGWWjCpTnA";
const GRAPHQL: &str = "https://x.com/i/api/graphql/2ICDjqPd81tulZcYrtpTuQ/TweetResultByRestId";

pub fn matches(url: &str) -> bool {
    tweet(url).is_some()
}

/// The post id and, for `.../video/<n>`, which of its videos (1-based).
fn tweet(url: &str) -> Option<(String, Option<usize>)> {
    let h = host(url);
    if !matches!(h.as_str(), "x.com" | "twitter.com" | "mobile.twitter.com" | "mobile.x.com" | "fxtwitter.com" | "vxtwitter.com" | "fixupx.com") {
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

/// The post as the legacy object (`full_text`, `extended_entities`, ...) with the author's names added.
async fn via_graphql(http: &Http, id: &str) -> Result<Value> {
    let bearer = format!("Bearer {BEARER}");
    let cookies = http.cookie_header("https://x.com/").unwrap_or_default();
    let (auth, ct0) = (cookie_value(&cookies, "auth_token"), cookie_value(&cookies, "ct0"));
    let guest;
    let mut headers: Vec<(&str, &str)> = vec![("Authorization", &bearer), ("x-twitter-client-language", "en"), ("x-twitter-active-user", "yes")];
    if let (Some(_), Some(ct0)) = (&auth, &ct0) {
        headers.push(("x-csrf-token", ct0));
        headers.push(("x-twitter-auth-type", "OAuth2Session"));
    } else {
        let g = http.post_empty("https://api.x.com/1.1/guest/activate.json", &[("Authorization", &bearer)]).await?;
        guest = jstr(&g, &["guest_token"]).ok_or_else(|| ExtractError::parse("X gave no guest token"))?;
        headers.push(("x-guest-token", &guest));
    }
    let d = http.get_json(&graphql_url(id), &headers).await?;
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
        "_screen_name": d["user"]["screen_name"], "_name": d["user"]["name"],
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
    let (id, which) = tweet(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let post = match via_graphql(http, &id).await {
        Ok(p) => p,
        Err(e) if e.code == "LOGIN_REQUIRED" => return Err(e),
        Err(e) => via_syndication(http, &id).await.map_err(|_| e)?,
    };
    let videos: Vec<&Value> = post["extended_entities"]["media"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| matches!(jstr(m, &["type"]).as_deref(), Some("video" | "animated_gif")))
        .collect();
    if videos.is_empty() {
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
}
