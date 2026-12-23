//! EUscreen (`euscreen.eu/item.html?id=<id>`): Europe's broadcast archive. Its player app (Noterik's "Lou" servlet)
//! is asked for a screen, then for the item, whose answer calls `setVideo({...})` and `setData({...})`.

use super::common::{js_object_at, re};
use crate::extract::util::{jstr, parse_duration};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;
use std::sync::OnceLock;

const SERVLET: &str = "https://euscreen.eu/lou/LouServlet/domain/euscreenxl/html5application/euscreenxlitem";
const PAYLOAD: &str = "<fsxml><screen><properties><screenId>-1</screenId></properties><capabilities id=\"1\"><properties><platform>Win32</platform><appcodename>Mozilla</appcodename><appname>Netscape</appname><appversion>5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/94.0.4606.71 Safari/537.36</appversion><useragent>Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/94.0.4606.71 Safari/537.36</useragent><cookiesenabled>true</cookiesenabled><screenwidth>784</screenwidth><screenheight>758</screenheight><orientation>undefined</orientation><smt_browserid>Sat, 07 Oct 2021 08:56:50 GMT</smt_browserid><smt_sessionid>1633769810758</smt_sessionid></properties></capabilities></screen></fsxml>";

fn item_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?euscreen\.eu/(?:euscreen-collections/)?item\.html\?id=([^&?$/#]+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    item_id(url).is_some()
}

async fn post(http: &Http, url: &str, body: String) -> Result<String> {
    let r = http
        .client()
        .post(url)
        .header("User-Agent", &http.user_agent)
        .header("Content-Type", "text/plain")
        .body(body)
        .send()
        .await
        .map_err(|e| ExtractError::new("NETWORK", format!("EUscreen: {e}")))?;
    if !r.status().is_success() {
        return Err(ExtractError::new("HTTP_STATUS", format!("EUscreen answered {}", r.status())));
    }
    r.text().await.map_err(|e| ExtractError::new("NETWORK", e.to_string()))
}

/// The object a `<name>({...})($end$)` call of the servlet's answer passes.
fn call_arg(js: &str, name: &str) -> Option<Value> {
    let marker = format!("{name}({{");
    js.match_indices(&marker).find_map(|(i, _)| js_object_at(js, i + name.len() + 1))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = item_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let screen = post(http, &format!("{SERVLET}?actionlist=itempage&id={}", crate::extract::util::enc(&id)), PAYLOAD.into()).await?;
    let js = post(http, SERVLET, screen.replace("screenid", "screenId")).await?;
    let video = call_arg(&js, "setVideo").ok_or_else(|| ExtractError::unavailable("EUscreen: no video for this item"))?;
    let data = call_arg(&js, "setData").unwrap_or(Value::Null);
    let formats: Vec<Format> = video["sources"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .filter_map(|(i, s)| {
            let src = jstr(s, &["src"])?;
            let ext = crate::extract::util::url_ext(&src).unwrap_or_else(|| "mp4".into());
            Some(Format::http(&format!("http-{i}"), &src, &ext))
        })
        .collect();
    if formats.is_empty() {
        return Err(ExtractError::unavailable("EUscreen: this item has no playable video"));
    }
    let desc = [jstr(&data, &["summaryOriginal"]), jstr(&data, &["summaryEnglish"])].into_iter().flatten().collect::<Vec<_>>().join("\n");
    Ok(Extracted::Video(Media {
        title: jstr(&data, &["originalTitle"]).or_else(|| jstr(&data, &["title"])).unwrap_or(id.clone()),
        id,
        extractor: "EUScreen".into(),
        webpage_url: url.into(),
        duration: jstr(&data, &["duration"]).and_then(|d| parse_duration(&d)),
        description: Some(desc).filter(|d| !d.is_empty()),
        uploader: jstr(&data, &["provider"]),
        channel: jstr(&data, &["series"]).or_else(|| jstr(&data, &["seriesEnglish"])),
        thumbnail: jstr(&data, &["screenshot"]).or_else(|| jstr(&video, &["screenshot"])),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_answer() {
        assert_eq!(item_id("https://euscreen.eu/item.html?id=EUS_0EBCBF356BFC4E12A014023BA41BD98C").as_deref(), Some("EUS_0EBCBF356BFC4E12A014023BA41BD98C"));
        assert!(matches("https://euscreen.eu/euscreen-collections/item.html?id=EUS_1"));
        let js = r#"x setVideo(" + data + ")"); setVideo({"sources":[{"src":"https:\/\/s\/raw.mp4"}]})($end$)put setData({"originalTitle":"T","duration":"318"})($end$)"#;
        assert_eq!(call_arg(js, "setVideo").unwrap()["sources"][0]["src"], "https://s/raw.mp4");
        assert_eq!(call_arg(js, "setData").unwrap()["originalTitle"], "T");
    }
}
