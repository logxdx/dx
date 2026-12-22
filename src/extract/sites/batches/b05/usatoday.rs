//! USA TODAY (`usatoday.com/...`): the page's video, from the older `ui-video-data` element or Gannett's player data
//! (`data-c-vpdata`). Videos on Brightcove go to dx's Brightcove extractor; Gannett's own player data gives its HLS/MP4
//! links directly.

use super::common::search;
use crate::extract::util::{host, html_unescape, jnum, jstr, parse_duration, path_parts, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use regex::Regex;
use serde_json::Value;

pub fn matches(url: &str) -> bool {
    host(url) == "usatoday.com" && !path_parts(url).is_empty()
}

fn brightcove(account: &str, id: &str) -> String {
    format!("https://players.brightcove.net/{account}/default_default/index.html?videoId={id}")
}

/// The JSON in `<... class="ui-video-data" ...>{...}</...>` (the page's `?ajax=true` form).
fn ui_video_data(html: &str) -> Option<Value> {
    let body = search(html, &[r#"(?s)<[^>]+class=["']ui-video-data["'][^>]*>(.*?)</"#])?;
    serde_json::from_str(&html_unescape(body.trim())).ok()
}

/// Every `data-c-vpdata='{...}'` player object.
fn vpdata(html: &str) -> Vec<Value> {
    let re = Regex::new(r#"data-c-vpdata=(?:"([^"]+)"|'([^']+)')"#).unwrap();
    re.captures_iter(html).filter_map(|c| c.get(1).or(c.get(2))).filter_map(|m| serde_json::from_str(&html_unescape(m.as_str())).ok()).collect()
}

/// A string field under any of `keys`.
fn any_str(v: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| jstr(v, &[k]))
}

/// The media links a Gannett player object carries (`hlsURL`, `mp4URL`, `streams`, ...): any http(s) link to an
/// `.m3u8` or `.mp4`.
fn gannett_formats(v: &Value) -> Vec<Format> {
    let mut urls = Vec::new();
    fn walk(v: &Value, out: &mut Vec<String>) {
        match v {
            Value::String(s) if s.starts_with("http") && matches!(url_ext(s).as_deref(), Some("m3u8" | "mp4")) => out.push(s.clone()),
            Value::Array(a) => a.iter().for_each(|x| walk(x, out)),
            Value::Object(m) => m.values().for_each(|x| walk(x, out)),
            _ => {}
        }
    }
    walk(v, &mut urls);
    let mut out: Vec<Format> = Vec::new();
    for u in urls {
        if out.iter().any(|f| f.url == u) {
            continue;
        }
        let n = out.len();
        out.push(if url_ext(&u).as_deref() == Some("m3u8") { Format::hls(&format!("hls-{n}"), &u) } else { Format::http(&format!("mp4-{n}"), &u, "mp4") });
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let sep = if url.contains('?') { '&' } else { '?' };
    let ajax = format!("{}{sep}ajax=true", url.split('#').next().unwrap_or(url));
    let (page, html) = http.get_text(&ajax, &[]).await.map_err(|e| {
        // Gannett answers 402 "Access Restricted" to visitors it turns away (by region or as a bot).
        if e.message.contains(" 402 ") {
            ExtractError::new("GEO_BLOCKED", "USA TODAY: the site answered \"Access Restricted\" (402) from here; try --proxy")
        } else {
            e
        }
    })?;
    if let Some(vd) = ui_video_data(&html) {
        let item = &vd["asset_metadata"]["items"];
        let account = any_str(item, &["brightcoveaccount"]).unwrap_or_else(|| "29906170001".into());
        if let Some(bc) = any_str(item, &["brightcoveid"]).or_else(|| any_str(&vd, &["brightcove_id"])) {
            return Ok(Extracted::Url { url: brightcove(&account, &bc) });
        }
    }
    let players = vpdata(&html);
    let v = players.first().ok_or_else(|| ExtractError::unavailable("USA TODAY: no video on this page"))?;
    if let Some(bc) = any_str(v, &["brightcoveId", "brightcove_id", "brightcoveid"]) {
        let account = any_str(v, &["brightcoveAccount", "brightcoveaccount", "brightcoveAccountId"]).unwrap_or_else(|| "29906170001".into());
        return Ok(Extracted::Url { url: brightcove(&account, &bc) });
    }
    let formats = gannett_formats(v);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("USA TODAY: no playable video link in the page's player data"));
    }
    let id = any_str(v, &["id", "videoId", "assetId"]).unwrap_or_else(|| path_parts(&page).last().cloned().unwrap_or_default());
    Ok(Extracted::Video(Media {
        title: any_str(v, &["title", "headline"]).unwrap_or_else(|| id.clone()),
        id,
        extractor: "usatoday".into(),
        webpage_url: page.replace("?ajax=true", "").replace("&ajax=true", ""),
        description: any_str(v, &["description", "promoBrief"]),
        thumbnail: any_str(v, &["thumbnail", "image", "posterImage"]).filter(|t| t.starts_with("http")),
        duration: jnum(v, &["duration"]).or_else(|| any_str(v, &["length"]).as_deref().and_then(parse_duration)),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls_and_player_data() {
        assert!(matches("http://www.usatoday.com/media/cinematic/video/81729424/us-france-warn-syrian-regime-ahead-of-new-peace-talks/"));
        assert!(matches("https://www.usatoday.com/story/tech/science/2018/08/21/yellowstone-supervolcano-eruption-stop-worrying-its-blow/973633002/"));
        assert!(!matches("https://www.usatoday.com/"));
        let h = r#"<div class="ui-video-data" style="display:none">{"id":81729424,"title":"T","brightcove_id":"4799374959001","asset_metadata":{"items":{"brightcoveaccount":"28911775001"}}}</div>"#;
        let vd = ui_video_data(h).unwrap();
        assert_eq!(any_str(&vd, &["brightcove_id"]).as_deref(), Some("4799374959001"));
        let h = r#"<div data-c-vpdata="{&quot;id&quot;:&quot;1&quot;,&quot;title&quot;:&quot;T&quot;,&quot;hls&quot;:&quot;https://x/a.m3u8&quot;,&quot;mp4&quot;:[&quot;https://x/b.mp4&quot;,&quot;https://x/a.m3u8&quot;]}"></div>"#;
        let p = vpdata(h);
        assert_eq!(p.len(), 1);
        let f = gannett_formats(&p[0]);
        assert_eq!(f.iter().map(|f| f.format_id.as_str()).collect::<Vec<_>>().len(), 2);
        assert_eq!(gannett_formats(&json!({"a": "https://x/c.jpg"})).len(), 0);
    }
}
