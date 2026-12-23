//! Rokfin: posts and streams (`rokfin.com/post/<n>`, `rokfin.com/stream/<n>`), stacks (`rokfin.com/stack/<n>`) and
//! channels (`rokfin.com/<name>`, the newest posts). All from the public v2 API; premium posts need a subscriber's
//! session: with `--cookies` holding a signed-in Keycloak session for `secure.rokfin.com`, the web client's silent
//! sign-in gets a bearer token (yt-dlp's password sign-in is not ported). An upcoming stream answers NOT_LIVE.

use super::common::re;
use crate::extract::util::{date_from_unix, jnum, jstr, unix_from_iso, url_ext};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;
use std::sync::OnceLock;

const API: &str = "https://prod-api-v2.production.rokfin.com/api/v2/public/";
const AUTH: &str = "https://secure.rokfin.com/auth/realms/rokfin-web/protocol/openid-connect";

#[derive(Debug, PartialEq)]
enum Page {
    Item(String, String),
    Stack(String),
    Channel(String),
}

fn page(url: &str) -> Option<Page> {
    static ITEM: OnceLock<regex::Regex> = OnceLock::new();
    static STACK: OnceLock<regex::Regex> = OnceLock::new();
    static CH: OnceLock<regex::Regex> = OnceLock::new();
    if let Some(c) = re(&ITEM, r"^https?://(?:www\.)?rokfin\.com/((post|stream)/\d+)").captures(url) {
        return Some(Page::Item(c[1].to_string(), c[2].to_string()));
    }
    if let Some(c) = re(&STACK, r"^https?://(?:www\.)?rokfin\.com/stack/([^/?#]+)").captures(url) {
        return Some(Page::Stack(c[1].to_string()));
    }
    let c = re(&CH, r"^https?://(?:www\.)?rokfin\.com/([^/?#]+)/?(?:[?#]|$)").captures(url)?;
    let name = c[1].to_string();
    const SITE: &[&str] = &["feed", "discover", "channels", "post", "stream", "stack", "login", "signup", "about", "terms", "privacy", "help", "search", "settings", "pricing", "faq"];
    (!SITE.contains(&name.to_ascii_lowercase().as_str())).then_some(Page::Channel(name))
}

pub fn matches(url: &str) -> bool {
    page(url).is_some()
}

/// A bearer token from the web client's silent sign-in, when `--cookies` hold a Rokfin session.
async fn token(http: &Http) -> Option<String> {
    let auth = format!("{AUTH}/auth");
    if !http.has_cookies_for(&auth) {
        return None;
    }
    let u = format!("{auth}?client_id=web&prompt=none&redirect_uri=https%3A%2F%2Frokfin.com%2Fsilent-check-sso.html&response_mode=fragment&response_type=code&scope=openid");
    let mut rb = http.no_redirect_client().get(&u).header("User-Agent", &http.user_agent);
    if let Some(c) = http.cookie_header(&u) {
        rb = rb.header("Cookie", c);
    }
    let r = rb.send().await.ok()?;
    let loc = r.headers().get("location")?.to_str().ok()?.to_string();
    let code = loc.split_once('#')?.1.split('&').find_map(|kv| kv.strip_prefix("code="))?.to_string();
    let body = http
        .post_form(
            &format!("{AUTH}/token"),
            &[("code", code.as_str()), ("client_id", "web"), ("grant_type", "authorization_code"), ("redirect_uri", "https://rokfin.com/silent-check-sso.html")],
            &[],
        )
        .await
        .ok()?;
    let v: Value = serde_json::from_str(&body).ok()?;
    Some(format!("{} {}", jstr(&v, &["token_type"])?, jstr(&v, &["access_token"])?))
}

/// The HLS link of a post or stream (its storyboard names the stream when `url` is missing or `fake.m3u8`).
fn video_url(m: &Value) -> Option<String> {
    let u = jstr(m, &["url"]).or_else(|| jstr(m, &["content", "contentUrl"])).filter(|u| u.starts_with("http") && !u.ends_with("fake.m3u8"));
    if u.is_some() {
        return u;
    }
    static SB: OnceLock<regex::Regex> = OnceLock::new();
    let tl = jstr(m, &["timelineUrl"]).or_else(|| jstr(m, &["content", "timelineUrl"]))?;
    re(&SB, r"https?://[^/]+/([^/]+)/storyboard\.vtt").captures(&tl).map(|c| format!("https://stream.v.rokfin.com/{}.m3u8", &c[1]))
}

fn media_from(m: &Value, id: &str, kind: &str, url: &str) -> Result<Media> {
    let scheduled = jstr(m, &["scheduledAt"]).and_then(|t| unix_from_iso(&t));
    let stopped = jstr(m, &["stoppedAt"]).is_some();
    let is_live = kind == "stream" && !stopped && scheduled.is_none();
    let mut formats = Vec::new();
    if let Some(u) = video_url(m) {
        formats.push(if url_ext(&u).as_deref() == Some("m3u8") { Format::hls("hls", &u) } else { Format::http("http", &u, url_ext(&u).as_deref().unwrap_or("mp4")) });
    }
    if formats.is_empty() {
        if m["premiumPlan"].as_i64().unwrap_or(0) != 0 || m["premium"].as_bool() == Some(true) {
            return Err(ExtractError::login("Rokfin: this video is only available to premium users (pass --cookies)"));
        }
        if let Some(s) = scheduled {
            return Err(ExtractError::new("NOT_LIVE", format!("Rokfin: the stream is offline; scheduled for {} (UTC date)", date_from_unix(s))));
        }
        return Err(ExtractError::unavailable("Rokfin: no stream for this post"));
    }
    let ts = scheduled
        .or_else(|| jnum(m, &["postedAtMilli"]).map(|n| (n / 1000.0) as i64))
        .or_else(|| jstr(m, &["creationDateTime"]).and_then(|t| unix_from_iso(&t)));
    let creator = if m["createdBy"].is_object() { &m["createdBy"] } else { &m["creator"] };
    Ok(Media {
        id: id.to_string(),
        title: jstr(m, &["title"]).or_else(|| jstr(m, &["content", "contentTitle"])).unwrap_or_else(|| id.to_string()),
        extractor: "Rokfin".into(),
        webpage_url: url.to_string(),
        description: jstr(m, &["description"]).or_else(|| jstr(m, &["content", "contentDescription"])),
        duration: jnum(m, &["content", "duration"]),
        like_count: jnum(m, &["likeCount"]).map(|n| n as u64),
        channel: jstr(creator, &["name"]),
        channel_id: jstr(creator, &["id"]),
        uploader: jstr(creator, &["username"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        tags: m["tags"].as_array().into_iter().flatten().filter_map(|t| jstr(t, &["title"])).collect(),
        is_live: Some(is_live),
        formats,
        ..Default::default()
    })
}

/// The entries of a stack or channel page answer.
fn entries(v: &Value) -> Vec<Entry> {
    v["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| {
            let kind = match jstr(c, &["mediaType"])?.as_str() {
                "video" | "audio" => "post",
                "stream" | "dead_stream" => "stream",
                "stack" => "stack",
                _ => return None,
            };
            let id = if kind == "post" { jstr(c, &["id"]) } else { jstr(c, &["mediaId"]) }?;
            Some(Entry { url: format!("https://rokfin.com/{kind}/{id}"), id: Some(format!("{kind}/{id}")), title: jstr(c, &["content", "contentTitle"]), ..Default::default() })
        })
        .collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match page(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Page::Item(id, kind) => {
            let tok = token(http).await;
            let h: Vec<(&str, &str)> = tok.as_deref().map(|t| vec![("Authorization", t)]).unwrap_or_default();
            let m = http.get_json(&format!("{API}{id}"), &h).await?;
            Ok(Extracted::Video(media_from(&m, &id, &kind, url)?))
        }
        Page::Stack(id) => {
            let v = http.get_json(&format!("{API}stack/{id}"), &[]).await?;
            Ok(Extracted::Playlist(Playlist { id: id.clone(), title: id, extractor: "rokfin:stack".into(), webpage_url: url.to_string(), entries: entries(&v), ..Default::default() }))
        }
        Page::Channel(name) => {
            let info = http.get_json(&format!("{API}user/{name}"), &[]).await?;
            let cid = jstr(&info, &["id"]).ok_or_else(|| ExtractError::unavailable(format!("Rokfin: no channel named {name}")))?;
            let mut all = Vec::new();
            for page in 0..200 {
                let v = http.get_json(&format!("{API}user/{name}/posts?page={page}&size=50"), &[]).await?;
                let got = entries(&v);
                let empty = v["content"].as_array().is_none_or(|a| a.is_empty());
                all.extend(got);
                let total = jnum(&v, &["totalPages"]).map(|n| n as i64);
                if empty || v["last"].as_bool() == Some(true) || total.is_some_and(|t| page + 1 >= t) {
                    break;
                }
            }
            Ok(Extracted::Playlist(Playlist {
                id: format!("{cid}-new"),
                title: format!("{name} - New"),
                extractor: "rokfin:channel".into(),
                webpage_url: url.to_string(),
                entries: all,
                ..Default::default()
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links() {
        assert_eq!(page("https://www.rokfin.com/post/57548/Mitt-Romneys-Crazy-Solution-To-Climate-Change"), Some(Page::Item("post/57548".into(), "post".into())));
        assert_eq!(page("https://rokfin.com/stream/31332/The-Grayzone"), Some(Page::Item("stream/31332".into(), "stream".into())));
        assert_eq!(page("https://www.rokfin.com/stack/271/Tulsi-Gabbard"), Some(Page::Stack("271".into())));
        assert_eq!(page("https://rokfin.com/TheConvoCouch"), Some(Page::Channel("TheConvoCouch".into())));
        assert!(page("https://rokfin.com/discover").is_none());
        assert!(page("https://rokfin.com/feed/").is_none());
    }

    #[test]
    fn answers() {
        let m = json!({"content": {"contentTitle": "Mitt", "contentUrl": "fake.m3u8", "duration": 213.0, "timelineUrl": "https://image.v.rokfin.com/n8jV9/storyboard.vtt"},
            "createdBy": {"id": 65429, "username": "TheJimmyDoreShow", "name": "Jimmy Dore"}, "creationDateTime": "2021-10-23T14:07:09Z", "tags": [{"title": "x"}]});
        let md = media_from(&m, "post/57548", "post", "u").unwrap();
        assert_eq!(md.formats[0].url, "https://stream.v.rokfin.com/n8jV9.m3u8");
        assert_eq!(md.channel_id.as_deref(), Some("65429"));
        assert_eq!(md.upload_date.as_deref(), Some("20211023"));
        assert_eq!(media_from(&json!({"premiumPlan": 1}), "post/1", "post", "u").unwrap_err().code, "LOGIN_REQUIRED");
        let s = json!({"content": [{"id": 1, "mediaType": "video"}, {"mediaId": 5, "mediaType": "dead_stream"}, {"mediaType": "x"}]});
        let e = entries(&s);
        assert_eq!(e.iter().map(|e| e.url.as_str()).collect::<Vec<_>>(), vec!["https://rokfin.com/post/1", "https://rokfin.com/stream/5"]);
    }
}
