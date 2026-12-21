//! TikTok videos (`tiktok.com/@<user>/video/<id>`, `vm.tiktok.com/<code>` and `vt.` short links): the page's
//! rehydration data holds the video's play links, which only answer with the cookies the page set, so those go with
//! every format. When TikTok answers with a bot check instead, pass `--cookies` from a browser session.

use crate::extract::util::{date_from_unix, host, jnum, jstr, path_parts, title_from_text};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

pub fn matches(url: &str) -> bool {
    let h = host(url);
    let p = path_parts(url);
    match h.as_str() {
        "vm.tiktok.com" | "vt.tiktok.com" => !p.is_empty(),
        "tiktok.com" => (p.len() >= 3 && p[0].starts_with('@') && (p[1] == "video" || p[1] == "photo")) || (p.len() >= 2 && p[0] == "v"),
        _ => false,
    }
}

fn data_script(html: &str) -> Option<Value> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r#"(?s)<script[^>]+id="(?:__UNIVERSAL_DATA_FOR_REHYDRATION__|SIGI_STATE|sigi-persisted-data)"[^>]*>(.*?)</script>"#).unwrap()
    });
    serde_json::from_str(re.captures(html)?.get(1)?.as_str()).ok()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (page, html, set_cookies) = http.get_with_cookies(url, &[]).await?;
    // Where TikTok is banned (India, for one) every page redirects to `/<country>/about`.
    let landed = path_parts(&page);
    if landed.last().map(String::as_str) == Some("about") && !landed.iter().any(|s| s == "video") {
        return Err(ExtractError::new("GEO_BLOCKED", format!("TikTok is not available from this network (sent to {page}); use --proxy")));
    }
    let data = data_script(&html).ok_or_else(|| {
        if html.contains("id=\"cs\"") || html.contains("Please wait") {
            ExtractError::new("BLOCKED", "TikTok answered with a bot check; pass --cookies from a browser session that has opened tiktok.com")
        } else {
            ExtractError::parse("TikTok page without video data")
        }
    })?;
    let detail = &data["__DEFAULT_SCOPE__"]["webapp.video-detail"];
    let item = if detail.is_object() {
        if let Some(code) = detail["statusCode"].as_i64().filter(|c| *c != 0) {
            let msg = jstr(detail, &["statusMsg"]).unwrap_or_else(|| format!("status {code}"));
            return Err(ExtractError::unavailable(format!("TikTok: {msg}")));
        }
        detail["itemInfo"]["itemStruct"].clone()
    } else {
        // The older SIGI layout: ItemModule keyed by id.
        data["ItemModule"].as_object().and_then(|m| m.values().next().cloned()).unwrap_or(Value::Null)
    };
    let id = jstr(&item, &["id"]).ok_or_else(|| ExtractError::parse("TikTok page without the video"))?;
    let v = &item["video"];
    if item["imagePost"].is_object() && jstr(v, &["playAddr"]).is_none() {
        return Err(ExtractError::unavailable("this TikTok post is a photo slideshow, not a video"));
    }

    // Media links are tied to the page's cookies, user agent and referer.
    let mut cookie = set_cookies.join("; ");
    if let Some(user) = http.cookie_header(&page) {
        cookie = if cookie.is_empty() { user } else { format!("{user}; {cookie}") };
    }
    let dress = |f: Format| {
        let f = f.header("Referer", "https://www.tiktok.com/").header("User-Agent", &http.user_agent);
        if cookie.is_empty() { f } else { f.header("Cookie", &cookie) }
    };
    let mut formats = Vec::new();
    for b in v["bitrateInfo"].as_array().into_iter().flatten() {
        let Some(u) = b.pointer("/PlayAddr/UrlList").and_then(Value::as_array).and_then(|l| l.last()).and_then(Value::as_str) else { continue };
        let mut f = Format::http(&jstr(b, &["GearName"]).unwrap_or_else(|| "play".into()), u, "mp4");
        f.width = jnum(b, &["PlayAddr", "Width"]).map(|x| x as u32);
        f.height = jnum(b, &["PlayAddr", "Height"]).map(|x| x as u32);
        f.filesize = jnum(b, &["PlayAddr", "DataSize"]).map(|x| x as u64);
        f.tbr = jnum(b, &["Bitrate"]).map(|x| x / 1000.0);
        f.vcodec = jstr(b, &["CodecType"]).map(|c| if c.contains("265") || c.contains("hevc") { "h265".into() } else { "h264".into() });
        formats.push(dress(f));
    }
    if let Some(u) = jstr(v, &["playAddr"]) {
        let mut f = Format::http("play", &u, "mp4");
        f.width = jnum(v, &["width"]).map(|x| x as u32);
        f.height = jnum(v, &["height"]).map(|x| x as u32);
        f.tbr = jnum(v, &["bitrate"]).map(|x| x / 1000.0);
        f.preference = Some(-1);
        formats.push(dress(f));
    }
    if let Some(u) = jstr(v, &["downloadAddr"]) {
        let mut f = Format::http("download", &u, "mp4");
        f.format_note = Some("watermarked".into());
        f.preference = Some(-2);
        formats.push(dress(f));
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("TikTok returned no playable file for this video"));
    }
    let desc = jstr(&item, &["desc"]).unwrap_or_default();
    let ts = jnum(&item, &["createTime"]).map(|t| t as i64);
    let user = jstr(&item, &["author", "uniqueId"]).or_else(|| jstr(&item, &["author"]));
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: title_from_text(&desc, 80).unwrap_or_else(|| format!("TikTok video #{id}")),
        extractor: "tiktok".into(),
        webpage_url: format!("https://www.tiktok.com/@{}/video/{id}", user.clone().unwrap_or_else(|| "_".into())),
        uploader: user,
        uploader_id: jstr(&item, &["author", "id"]),
        channel: jstr(&item, &["author", "nickname"]),
        description: (!desc.is_empty()).then_some(desc),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jnum(v, &["duration"]),
        view_count: jnum(&item, &["stats", "playCount"]).map(|x| x as u64),
        like_count: jnum(&item, &["stats", "diggCount"]).map(|x| x as u64),
        thumbnail: jstr(v, &["cover"]).or_else(|| jstr(v, &["originCover"])),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn links() {
        assert!(super::matches("https://www.tiktok.com/@leenabhushan/video/6748451240264420610"));
        assert!(super::matches("https://vm.tiktok.com/ZMabc123/"));
        assert!(!super::matches("https://www.tiktok.com/explore"));
    }
}
