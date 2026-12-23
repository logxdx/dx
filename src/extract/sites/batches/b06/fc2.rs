//! FC2 Video (`video.fc2.com/[<lang>/][a/]content/<id>`, the old `flv2.swf?i=<id>` embeds) and FC2 Live
//! (`live.fc2.com/<channel>`), as yt-dlp's FC2 extractors. A video's file comes from the `api/v3/videoplaylist`
//! API (an MP4, or an HLS playlist when its `type` is 2). A live channel hands out its HLS playlists over the
//! control WebSocket the site's player opens; the player keeps that socket alive with a heartbeat while it plays,
//! and so does dx (in the background, for as long as dx runs), as yt-dlp's FC2 live downloader does.

use super::common::{media, rx, search, unescape};
use crate::extract::util::{html_title, jstr, meta, query_param, url_join};
use crate::extract::{ExtractError, Extracted, Format, Http, Result};
use crate::extract::ws;
use serde_json::Value;

#[derive(Debug, PartialEq)]
enum Kind {
    Video(String),
    /// (id, title from the link)
    Embed(String, Option<String>),
    Live(String),
}

fn kind(url: &str) -> Option<Kind> {
    if let Some(c) = rx(r"^(?:https?://video\.fc2\.com/(?:[^/]+/)*content/|fc2:)([^/?#]+)").captures(url) {
        return Some(Kind::Video(c[1].to_string()));
    }
    if rx(r"^https?://video\.fc2\.com/flv2\.swf\?.+").is_match(url) {
        // The last `i=` is the video (the first is the player's own).
        let u = url::Url::parse(url).ok()?;
        let id = u.query_pairs().filter(|(k, _)| k == "i").map(|(_, v)| v.into_owned()).last()?;
        return Some(Kind::Embed(id, query_param(url, "tl")));
    }
    if let Some(c) = rx(r"^https?://live\.fc2\.com/(\d+)").captures(url) {
        return Some(Kind::Live(c[1].to_string()));
    }
    None
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

async fn video(http: &Http, url: Option<&str>, id: &str, link_title: Option<String>) -> Result<Extracted> {
    let mut title = link_title;
    let (mut thumbnail, mut description) = (None, None);
    let page_url = format!("https://video.fc2.com/content/{id}");
    if let Some(url) = url {
        // Some videos send visitors without an account to the login page; the API still answers for them.
        if let Ok((final_url, page)) = http.get_text(&url.replacen("http://", "https://", 1), &[]).await {
            if final_url.contains("/content/") {
                title = title.or_else(|| {
                    search(
                        &page,
                        &[
                            r#"<h2\s+class="videoCnt_title">([^<]+?)</h2>"#,
                            r#"\s+href="[^"]+"\s*title="([^"]+?)"\s*rel="nofollow">\s*<img"#,
                        ],
                    )
                    .map(|t| unescape(t.trim()))
                });
                thumbnail = meta(&page, &["og:image"]);
                description = meta(&page, &["og:description"]).map(|d| unescape(&d));
            }
        }
    }
    let pl = http.get_json(&format!("https://video.fc2.com/api/v3/videoplaylist/{id}?sh=1&fs=0"), &[("Referer", &page_url)]).await?;
    let nq = jstr(&pl, &["playlist", "nq"]).ok_or_else(|| ExtractError::unavailable("FC2: the video has no playable file"))?;
    let u = url_join("https://video.fc2.com/", &nq);
    let f = if pl["type"] == 2 { Format::hls("hls", &u) } else { Format::http("mp4", &u, "mp4") };
    let mut m = media("fc2", id, &title.unwrap_or_else(|| id.to_string()), &page_url);
    m.age_limit = None;
    m.thumbnail = thumbnail;
    m.description = description;
    m.formats = vec![f];
    Ok(Extracted::Video(m))
}

async fn live(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let page_url = format!("https://live.fc2.com/{id}/");
    let (_, page) = http.get_text(&page_url, &[]).await.unwrap_or_default();
    let member_body = http
        .post_form(
            "https://live.fc2.com/api/memberApi.php",
            &[("channel", "1"), ("profile", "1"), ("user", "1"), ("streamid", id)],
            &[("Referer", &page_url)],
        )
        .await?;
    let member: Value = serde_json::from_str(&member_body).map_err(|e| ExtractError::parse(format!("FC2 Live: member info ({e})")))?;
    let ch = &member["data"]["channel_data"];
    let version = ch["version"].as_str().map(str::to_string).or_else(|| ch["version"].as_u64().map(|v| v.to_string())).unwrap_or_default();
    let cs_body = http
        .post_form(
            "https://live.fc2.com/api/getControlServer.php",
            &[
                ("channel_id", id),
                ("mode", "play"),
                ("orz", ""),
                ("channel_version", &version),
                ("client_version", "2.1.0\n [1]"),
                ("client_type", "pc"),
                ("client_app", "browser_hls"),
                ("ipv6", ""),
            ],
            &[("X-Requested-With", "XMLHttpRequest"), ("Referer", &page_url)],
        )
        .await?;
    let cs: Value = serde_json::from_str(&cs_body).map_err(|e| ExtractError::parse(format!("FC2 Live: control server ({e})")))?;
    let token = cs["control_token"].as_str();
    if token.is_none() {
        if cs["status"].as_i64().unwrap_or(0) != 0 || cs["status"].as_str().is_some_and(|s| s != "0") {
            return Err(ExtractError::new("NOT_LIVE", format!("FC2 Live: channel {id} is not live now")));
        }
        return Err(ExtractError::parse("FC2 Live: no control token"));
    }
    let ws_base = jstr(&cs, &["url"]).ok_or_else(|| ExtractError::parse("FC2 Live: no control server"))?;
    let sep = if ws_base.contains('?') { '&' } else { '?' };
    let ws_url = format!("{ws_base}{sep}control_token={}", crate::extract::util::enc(token.unwrap_or_default()));

    let mut ws = ws::Ws::connect(&ws_url, "https://live.fc2.com", &http.user_agent, http.proxy.as_deref())
        .await
        .map_err(|e| ExtractError::new("NETWORK", format!("FC2 Live: control socket: {e}")))?;
    let deadline = std::time::Duration::from_secs(20);
    let wait = async {
        loop {
            let msg = ws.recv().await?.ok_or_else(|| "the socket was closed".to_string())?;
            if serde_json::from_str::<Value>(&msg).ok().is_some_and(|d| d["name"] == "connect_complete") {
                break;
            }
        }
        ws.send(r#"{"name":"get_hls_information","arguments":{},"id":1}"#).await?;
        loop {
            let msg = ws.recv().await?.ok_or_else(|| "the socket was closed".to_string())?;
            if let Ok(d) = serde_json::from_str::<Value>(&msg) {
                if d["name"] == "_response_" && d["id"] == 1 {
                    return Ok::<Value, String>(d);
                }
            }
        }
    };
    let info = tokio::time::timeout(deadline, wait)
        .await
        .map_err(|_| ExtractError::parse("FC2 Live: no answer on the control socket"))?
        .map_err(|e| ExtractError::new("NETWORK", format!("FC2 Live: control socket: {e}")))?;
    let mut formats = Vec::new();
    for (name, lists) in info["arguments"].as_object().into_iter().flatten() {
        for pl in lists.as_array().into_iter().flatten() {
            let Some(u) = pl["url"].as_str() else { continue };
            if pl["status"] == 0 && u.contains("master_playlist") {
                formats.push(Format::hls(name, u).header("Origin", "https://live.fc2.com").header("Referer", url));
            }
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("FC2 Live: the channel offers no playlist"));
    }
    keep_alive(ws);

    let mut title = meta(&page, &["og:title", "twitter:title"])
        .or_else(|| html_title(&page).map(|t| rx(r"\s+-\s+.+$").replace(&t, "").to_string()))
        .map(|t| unescape(&t));
    let mut uploader = None;
    if let Some(t) = &title {
        if let Some(c) = rx(r"^(.+?)\s*\[(.+?)\]$").captures(t) {
            uploader = Some(c[2].to_string());
            title = Some(c[1].to_string());
        }
    }
    let mut m = media("fc2:live", id, &title.or_else(|| jstr(ch, &["title"]).map(|t| unescape(&t))).unwrap_or_else(|| id.to_string()), &page_url);
    m.age_limit = Some(if ch["adult"].as_i64().unwrap_or(0) != 0 { 18 } else { 0 });
    m.description = meta(&page, &["og:description", "twitter:description"]).map(|d| unescape(&d)).or_else(|| jstr(ch, &["info"]).map(|d| unescape(&d)));
    m.uploader = uploader.or_else(|| jstr(&member, &["data", "profile_data", "name"]));
    m.uploader_id = Some(id.to_string());
    m.thumbnail = jstr(ch, &["image"]);
    m.is_live = Some(true);
    m.formats = formats;
    Ok(Extracted::Video(m))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Video(id) => video(http, (!url.starts_with("fc2:")).then_some(url), &id, None).await,
        Kind::Embed(id, title) => video(http, None, &id, title.or_else(|| Some(format!("FC2 video {id}")))).await,
        Kind::Live(id) => live(http, url, &id).await,
    }
}

/// Keeps the control socket open in the background, sending the player's heartbeat every 30 s, until it closes or
/// dx exits (the stream links stop working once it closes).
fn keep_alive(mut sock: ws::Ws) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(30));
        tick.tick().await;
        let mut id = 1u64;
        loop {
            tokio::select! {
                r = sock.recv() => if !matches!(r, Ok(Some(_))) { break },
                _ = tick.tick() => {
                    id += 1;
                    let hb = format!(r#"{{"name":"heartbeat","arguments":{{}},"id":{id}}}"#);
                    if sock.send(&hb).await.is_err() {
                        break;
                    }
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds() {
        assert_eq!(kind("http://video.fc2.com/en/content/20121103kUan1KHs"), Some(Kind::Video("20121103kUan1KHs".into())));
        assert_eq!(kind("http://video.fc2.com/en/content/20150125cEva0hDn/"), Some(Kind::Video("20150125cEva0hDn".into())));
        assert_eq!(kind("http://video.fc2.com/en/a/content/20130926eZpARwsF"), Some(Kind::Video("20130926eZpARwsF".into())));
        assert_eq!(kind("fc2:20121209FP73fxDx"), Some(Kind::Video("20121209FP73fxDx".into())));
        assert_eq!(
            kind("http://video.fc2.com/flv2.swf?t=2014&i=20130316kwishtf&i=201403223kCqB3Ez&d=2625&sj=11&tl=%E3%83%97%E3%83%AA%E3%82%BA%E3%83%B3"),
            Some(Kind::Embed("201403223kCqB3Ez".into(), Some("プリズン".into())))
        );
        assert_eq!(kind("https://live.fc2.com/57892267/"), Some(Kind::Live("57892267".into())));
        assert!(kind("https://video.fc2.com/").is_none());
    }
}
