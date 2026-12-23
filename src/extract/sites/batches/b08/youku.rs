//! Youku and Tudou videos (`v.youku.com/v_show/id_<id>.html`, `player.youku.com/player.php/sid/<id>`,
//! `play.tudou.com/v_show/id_<id>`, `video.tudou.com/v/<id>`) through the UPS API the web player calls (a `cna`
//! from Alibaba's log endpoint, the player's `ccode`), and show pages (`list.youku.com/show/id_<id>.html`).

use super::common::{cap, is_match, js_after, now_secs, rand_str, search, search_html};
use crate::extract::util::{enc, html_unescape, jnum, jstr, ju64, meta, url_join};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;

const VIDEO_RE: &str =
    r"^(?:https?://(?:(?:v|play(?:er)?)\.(?:youku|tudou)\.com/(?:v_show/id_|player\.php/sid/)|video\.tudou\.com/v/)|youku:)([A-Za-z0-9]+)";
const SHOW_RE: &str = r"^https?://list\.youku\.com/show/id_([0-9a-z]+)\.html";

pub fn matches(url: &str) -> bool {
    is_match(VIDEO_RE, url) || is_match(SHOW_RE, url)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(id) = cap(SHOW_RE, url, "") {
        return show(http, url, &id).await;
    }
    let id = cap(VIDEO_RE, url, "").ok_or_else(|| ExtractError::unsupported(url))?;
    video(http, url, &id).await
}

/// The stream type's format name (yt-dlp's `get_format_name`).
fn format_name(t: &str) -> Option<&'static str> {
    Some(match t {
        "3gp" => "h6",
        "3gphd" => "h5",
        "flv" | "flvhd" | "mp4hd2" | "mp4hd3" => "h4",
        "mp4" | "mp4hd" => "h3",
        "hd2" => "h2",
        "hd3" => "h1",
        _ => return None,
    })
}

async fn video(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    // The `cna` the player sends is the ETag of Alibaba's tracking script.
    let cna = http
        .client()
        .get("https://log.mmstat.com/eg.js")
        .send()
        .await
        .ok()
        .and_then(|r| r.headers().get("etag").and_then(|e| e.to_str().ok()).map(|e| e.trim_matches('"').to_string()))
        .unwrap_or_default();
    let ysuid = format!("{}{}", now_secs(), rand_str("abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ", 3));
    let cookie = format!("__ysuid={ysuid}; xreferrer=http://www.youku.com");
    let referer = if url.starts_with("http") { url.to_string() } else { format!("https://v.youku.com/v_show/id_{id}.html") };
    let api = format!(
        "https://ups.youku.com/ups/get.json?vid={id}&ccode=0564&client_ip=192.168.1.1&utid={}&client_ts={}",
        enc(&cna),
        now_secs() / 1000
    );
    let v = http.get_json(&api, &[("Referer", &referer), ("Cookie", &cookie)]).await?;
    let data = &v["data"];
    if let Some(err) = data["error"].as_object() {
        let note = err.get("note").and_then(|n| n.as_str()).map(html_unescape).unwrap_or_default();
        let code = err.get("code").and_then(|c| c.as_i64()).unwrap_or(0);
        return Err(if note.contains("因版权原因无法观看此视频") {
            ExtractError::new("GEO_BLOCKED", "Youku: this video is available in China only")
        } else if note.contains("该视频被设为私密") {
            ExtractError::login("Youku: this video is private")
        } else if note.contains("密码") || code == -2002 || code == -2003 {
            ExtractError::login("Youku: this video is password-protected")
        } else if code == -6004 {
            // "Suspicious activity detected on this account, playback restricted": a client block.
            ExtractError::new("BLOCKED", format!("Youku refused playback to this client (error {code}: {note})"))
        } else {
            ExtractError::unavailable(format!("Youku server reported error {code}: {note}"))
        });
    }
    let vd = &data["video"];
    let formats: Vec<Format> = data["stream"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|s| jstr(s, &["channel_type"]).as_deref() != Some("tail"))
        .filter_map(|s| {
            let u = jstr(s, &["m3u8_url"])?;
            let st = jstr(s, &["stream_type"]).unwrap_or_default();
            let fid = format_name(&st).map(str::to_string).unwrap_or(st);
            let mut f = Format::hls(&fid, &u);
            f.filesize = ju64(s, &["size"]);
            f.width = ju64(s, &["width"]).map(|n| n as u32);
            f.height = ju64(s, &["height"]).map(|n| n as u32);
            Some(f)
        })
        .collect();
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Youku gave no stream"));
    }
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title: jstr(vd, &["title"]).unwrap_or_else(|| id.to_string()),
        extractor: "youku".into(),
        webpage_url: referer,
        duration: jnum(vd, &["seconds"]),
        thumbnail: jstr(vd, &["logo"]),
        uploader: jstr(vd, &["username"]),
        uploader_id: jstr(vd, &["userid"]),
        tags: vd["tags"].as_array().into_iter().flatten().filter_map(|t| t.as_str().map(str::to_string)).collect(),
        formats,
        ..Default::default()
    }))
}

/// The `html` of a show-module JSONP answer (`cb({...})`).
async fn module_html(http: &Http, url: &str) -> Option<String> {
    let (_, body) = http.get_text(url, &[]).await.ok()?;
    let v: Value = js_after(&body, r"^\s*(?:/\*\*/)?\s*\w+\s*\(")?;
    jstr(&v, &["html"])
}

fn drama_links(html: &str) -> Vec<String> {
    let start = html.find("p-drama-grid").or_else(|| html.find("p-drama-half-row"));
    let Some(start) = start else { return Vec::new() };
    let re = crate::extract::util::regex_cached(r#"<a[^>]+href="([^"]+)""#).expect("re");
    re.captures_iter(&html[start..]).map(|c| url_join("http://v.youku.com/", &c[1])).filter(|u| u.contains("id_")).collect()
}

async fn show(http: &Http, url: &str, show_id: &str) -> Result<Extracted> {
    let (_, page) = http.get_text(url, &[]).await?;
    let config = js_after(&page, r"var\s+PageConfig\s*=").ok_or_else(|| ExtractError::parse("Youku show: no PageConfig"))?;
    let sid = jstr(&config, &["showid"]).ok_or_else(|| ExtractError::parse("Youku show: no show id"))?;
    let first = module_html(http, &format!("http://list.youku.com/show/module?id={sid}&tab=showInfo&callback=cb"))
        .await
        .ok_or_else(|| ExtractError::unavailable("Youku show: no episode list"))?;
    let mut links = drama_links(&first);
    let first_reload = search(&first, &[r#"<div[^>]+id="(reload_\d+)"#]);
    let reload_ids: Vec<String> = crate::extract::util::regex_cached(r#"<li[^>]+data-id="([^"]+)">"#)
        .expect("re")
        .captures_iter(&first)
        .map(|c| c[1].to_string())
        .collect();
    for r in reload_ids {
        if Some(&r) == first_reload.as_ref() {
            continue;
        }
        if let Some(h) = module_html(http, &format!("http://list.youku.com/show/episode?id={sid}&stage={}&callback=cb", enc(&r))).await {
            links.extend(drama_links(&h));
        }
    }
    let mut seen = std::collections::HashSet::new();
    links.retain(|l| seen.insert(l.clone()));
    let title = meta(&page, &["description"]).and_then(|d| d.split(',').next().map(str::to_string));
    Ok(Extracted::Playlist(Playlist {
        id: show_id.to_string(),
        title: title.or_else(|| search_html(&page, &[r"<title>([^<]+)"])).unwrap_or_else(|| show_id.to_string()),
        extractor: "youku:show".into(),
        webpage_url: url.to_string(),
        entries: links.into_iter().map(|u| Entry { url: u, ..Default::default() }).collect(),
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        for (u, id) in [
            ("http://player.youku.com/player.php/sid/XNDgyMDQ2NTQw/v.swf", "XNDgyMDQ2NTQw"),
            ("http://v.youku.com/v_show/id_XNjA1NzA2Njgw.html", "XNjA1NzA2Njgw"),
            ("https://play.tudou.com/v_show/id_XNjAxNjI2OTU3Ng==.html?", "XNjAxNjI2OTU3Ng"),
            ("http://video.tudou.com/v/XMjIyNzAzMTQ4NA==.html?f=46177805", "XMjIyNzAzMTQ4NA"),
        ] {
            assert_eq!(cap(VIDEO_RE, u, "").as_deref(), Some(id), "{u}");
        }
        assert_eq!(cap(SHOW_RE, "http://list.youku.com/show/id_zc7c670be07ff11e48b3f.html", "").as_deref(), Some("zc7c670be07ff11e48b3f"));
        assert!(!matches("https://www.youku.com/"));
        assert_eq!(format_name("mp4hd2"), Some("h4"));
    }

    #[test]
    fn drama_grid() {
        let h = r#"<div class="p-drama-grid"><a href="//v.youku.com/v_show/id_XMTI1.html">1</a><a href="/x">x</a></div>"#;
        assert_eq!(drama_links(h), vec!["http://v.youku.com/v_show/id_XMTI1.html".to_string()]);
    }
}
