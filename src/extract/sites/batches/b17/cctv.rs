//! CCTV / CNTV (央视网) video pages (`*.cctv.com`, `*.cntv.cn`, `ncpa-classic.com`): the page names the video's GUID,
//! and `vdn.apps.cntv.cn/api/getHttpVideoInfo.do` gives the title and an HLS link (plus sample MP4 clips).
//! As in yt-dlp, any page on those hosts is claimed; a page without a video answers VIDEO_UNAVAILABLE.

use crate::extract::util::{date_from_unix, enc, meta, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

pub fn matches(url: &str) -> bool {
    let Ok(u) = url::Url::parse(url) else { return false };
    if !matches!(u.scheme(), "http" | "https") {
        return false;
    }
    let h = u.host_str().unwrap_or("").to_ascii_lowercase();
    let cn = ["cntv.com", "cntv.cn", "cctv.com", "cctv.cn"].iter().any(|d| h.strip_suffix(d).is_some_and(|p| p.ends_with('.') && p.len() > 1));
    cn || h == "ncpa-classic.com" || h == "www.ncpa-classic.com"
}

/// The video GUID a CCTV page names (yt-dlp's list of patterns, in order).
fn guid(html: &str) -> Option<String> {
    [
        r#"var\s+guid\s*=\s*["']([\da-fA-F]+)"#,
        r#"videoCenterId(?:["']\s*,|:)\s*["']([\da-fA-F]+)"#,
        r#"changePlayer\s*\(\s*["']([\da-fA-F]+)"#,
        r#"load[Vv]ideo\s*\(\s*["']([\da-fA-F]+)"#,
        r#"var\s+initMyAray\s*=\s*["']([\da-fA-F]+)"#,
        r#"var\s+ids\s*=\s*\[["']([\da-fA-F]+)"#,
    ]
    .iter()
    .find_map(|p| crate::extract::util::regex_cached(p).ok()?.captures(html).map(|c| c[1].to_string()))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (_, html) = http.get_text(url, &[]).await?;
    let id = guid(&html).ok_or_else(|| ExtractError::unavailable("CCTV: no video on this page"))?;
    let api = format!("https://vdn.apps.cntv.cn/api/getHttpVideoInfo.do?pid={id}&url={}&idl=32&idlr=32&modifyed=false", enc(url));
    let data = http.get_json(&api, &[]).await?;
    let title = data["title"].as_str().filter(|t| !t.is_empty()).ok_or_else(|| ExtractError::unavailable("CCTV: video not found"))?;
    let mut formats = Vec::new();
    let video = &data["video"];
    for (q, key) in ["lowChapters", "chapters"].iter().enumerate() {
        if let Some(u) = video[key][0]["url"].as_str().filter(|u| u.starts_with("http")) {
            // Sample clips only, as yt-dlp ranks them.
            formats.push(Format { preference: Some(-10 + q as i32), ..Format::http(&format!("http-{q}"), u, "mp4") });
        }
    }
    if let Some(h) = data["hls_url"].as_str().filter(|u| u.starts_with("http")) {
        let h = crate::extract::util::regex_cached(r"maxbr=\d+&?").unwrap().replace_all(h, "").trim_end_matches(['?', '&']).to_string();
        formats.push(Format::hls("hls", &h));
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("CCTV returned no streams"));
    }
    // `f_pgmtime` is Beijing time.
    let ts = data["f_pgmtime"].as_str().and_then(|t| unix_from_iso(&format!("{}+08:00", t.replace(' ', "T"))));
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: title.to_string(),
        extractor: "CCTV".into(),
        webpage_url: url.to_string(),
        description: meta(&html, &["description"]),
        uploader: data["editer_name"].as_str().filter(|s| !s.is_empty()).map(str::to_string),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: video["totalLength"].as_f64().or_else(|| video["totalLength"].as_str()?.parse().ok()),
        thumbnail: data["image"].as_str().map(str::to_string),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert!(matches("http://sports.cntv.cn/2016/02/12/ARTIaBRxv4rTT1yWf1frW2wi160212.shtml"));
        assert!(matches("http://tv.cctv.com/2016/02/05/VIDEUS7apq3lKrHG9Dncm03B160205.shtml"));
        assert!(matches("http://www.ncpa-classic.com/2013/05/22/VIDE1369219508996867.shtml"));
        assert!(matches("http://tv.cntv.cn/video/C39296/e0210d949f113ddfb38d31f00a4e5c44"));
        assert!(!matches("http://cctv.com/x"));
        assert!(!matches("http://notcctv.com/x"));
    }

    #[test]
    fn guids() {
        assert_eq!(guid(r#"var guid = "efc5d49e5b3b4ab2""#).as_deref(), Some("efc5d49e5b3b4ab2"));
        assert_eq!(guid(r#"fo.addVariable("videoCenterId","5ecdbeab623f")"#).as_deref(), Some("5ecdbeab623f"));
        assert_eq!(guid("nothing"), None);
    }
}
