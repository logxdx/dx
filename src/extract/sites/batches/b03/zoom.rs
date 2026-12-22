//! Zoom cloud recordings (`<org>.zoom.us/rec/play/<id>`, `/rec/share/<id>`): the camera, screen-share and combined
//! MP4s from the recording player's `play/info` API, with transcript/caption/chapter VTTs; and Zoom Clips
//! (`zoom.us/clips/share/<id>`), an HLS stream signed with CloudFront cookies the share API sets. Passcode-protected
//! recordings answer LOGIN_REQUIRED (dx has no --video-password).

use super::common::js_after;
use crate::extract::util::{date_from_unix, jnum, jstr, ju64, query_param, url_join};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle};
use regex::Regex;
use std::collections::BTreeMap;

#[derive(Debug, PartialEq)]
enum Kind {
    /// (base url `https://x.zoom.us/`, play|share, id)
    Rec(String, String, String),
    Clip(String),
}

fn kind(url: &str) -> Option<Kind> {
    static RES: std::sync::OnceLock<(Regex, Regex)> = std::sync::OnceLock::new();
    let (rec, clip) = RES.get_or_init(|| {
        (
            Regex::new(r"^(https?://(?:[^./]+\.)?zoom\.us/)rec(?:ording)?/(play|share)/([\w.-]+)").unwrap(),
            Regex::new(r"^https?://(?:[^./]+\.)?zoom\.us/clips/share/([\w.-]+)").unwrap(),
        )
    });
    if let Some(c) = rec.captures(url) {
        return Some(Kind::Rec(c[1].to_string(), c[2].to_string(), c[3].to_string()));
    }
    clip.captures(url).map(|c| Kind::Clip(c[1].to_string()))
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Rec(base, ty, id) => recording(http, url, &base, &ty, &id).await,
        Kind::Clip(id) => clip(http, &id).await,
    }
}

async fn page_data(http: &Http, url: &str) -> Result<serde_json::Value> {
    let (_, page) = http.get_text(url, &[]).await?;
    if Regex::new(r#"<form[^>]+id=["']password_form["']"#).unwrap().is_match(&page) {
        return Err(ExtractError::login("Zoom: this recording is protected by a passcode, which dx can't send (no --video-password)"));
    }
    js_after(&page, r"window\.__data__\s*=").ok_or_else(|| {
        if page.contains("This recording does not exist") || page.contains("does not exist") {
            ExtractError::unavailable("Zoom: this recording does not exist or was deleted")
        } else {
            ExtractError::parse("Zoom: no page data in the recording page")
        }
    })
}

async fn recording(http: &Http, url: &str, base: &str, ty: &str, id: &str) -> Result<Extracted> {
    let start = query_param(url, "startTime");
    let mut play_url = url.to_string();
    let mut query: Vec<(String, String)> = Vec::new();
    if ty == "share" {
        let d = page_data(http, url).await?;
        let meeting = jstr(&d, &["meetingId"]).ok_or_else(|| ExtractError::parse("Zoom: no meeting id on the share page"))?;
        let info = http.get_json(&format!("{base}nws/recording/1.0/play/share-info/{}", crate::extract::util::enc(&meeting)), &[("Referer", url)]).await?;
        let redirect = jstr(&info, &["result", "redirectUrl"]).ok_or_else(|| {
            ExtractError::unavailable(format!("Zoom: {}", jstr(&info, &["errorMessage"]).unwrap_or_else(|| "share link has no recording".into())))
        })?;
        play_url = url_join(base, &redirect);
        if let Some(s) = &start {
            play_url = format!("{play_url}{}startTime={s}", if play_url.contains('?') { '&' } else { '?' });
        }
        query.push(("continueMode".into(), "true".into()));
    }
    let d = page_data(http, &play_url).await?;
    let file_id = jstr(&d, &["fileId"]).ok_or_else(|| ExtractError::parse("Zoom: unable to extract the file id"))?;
    if let Some(s) = start {
        query.push(("startTime".into(), s));
    }
    let qs = url::form_urlencoded::Serializer::new(String::new()).extend_pairs(&query).finish();
    let info = http
        .get_json(&format!("{base}nws/recording/1.0/play/info/{file_id}{}{qs}", if qs.is_empty() { "" } else { "?" }), &[("Referer", &play_url)])
        .await?;
    let data = &info["result"];
    if data.is_null() {
        return Err(ExtractError::unavailable(format!("Zoom: {}", jstr(&info, &["errorMessage"]).unwrap_or_else(|| "no recording info".into()))));
    }
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for t in ["transcript", "cc", "chapter"] {
        if let Some(u) = jstr(data, &[&format!("{t}Url")]) {
            subtitles.insert(t.into(), vec![Subtitle { url: url_join(base, &u), ext: "vtt".into(), name: None }]);
        }
    }
    let mut formats = Vec::new();
    let res = |k: &str, i: &str| ju64(data, &[k, i]).map(|x| x as u32);
    if let Some(u) = jstr(data, &["viewMp4Url"]) {
        let mut f = Format::http("view", &u, "mp4");
        f.format_note = Some("Camera stream".into());
        f.width = res("viewResolvtions", "0");
        f.height = res("viewResolvtions", "1");
        f.filesize_approx = jnum(data, &["recording", "fileSizeInMB"]).map(|m| (m * 1024.0 * 1024.0) as u64);
        f.preference = Some(0);
        formats.push(f);
    }
    if let Some(u) = jstr(data, &["shareMp4Url"]) {
        let mut f = Format::http("share", &u, "mp4");
        f.format_note = Some("Screen share stream".into());
        f.width = res("shareResolvtions", "0");
        f.height = res("shareResolvtions", "1");
        f.preference = Some(-1);
        formats.push(f);
    }
    if let Some(u) = jstr(data, &["viewMp4WithshareUrl"]) {
        let mut f = Format::http("view_with_share", &u, "mp4");
        f.format_note = Some("Screen share with camera".into());
        if let Some(c) = Regex::new(r"_(\d+)x(\d+)\.mp4").unwrap().captures(u.split('?').next().unwrap_or("")) {
            f.width = c[1].parse().ok();
            f.height = c[2].parse().ok();
        }
        f.preference = Some(1);
        formats.push(f);
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Zoom: the recording has no playable file (the host may have disabled viewing)"));
    }
    Ok(Extracted::Video(Media {
        id: id.into(),
        title: jstr(data, &["meet", "topic"]).unwrap_or_else(|| id.into()),
        extractor: "zoom".into(),
        webpage_url: url.into(),
        duration: jnum(data, &["duration"]),
        formats,
        subtitles,
        http_headers: BTreeMap::from([("Referer".to_string(), base.to_string())]),
        ..Default::default()
    }))
}

async fn clip(http: &Http, id: &str) -> Result<Extracted> {
    let api = format!("https://zoomclips.zoom.us/nws/marvel/2.0/clips/share/{id}");
    let (_, body, cookies) = http.get_with_cookies(&api, &[]).await?;
    let v: serde_json::Value = serde_json::from_str(&body).map_err(|e| ExtractError::parse(format!("Zoom Clips: not JSON ({e})")))?;
    let r = &v["result"];
    let mi = &r["mediaInfo"];
    let play = jstr(mi, &["playUrl"]).ok_or_else(|| {
        ExtractError::unavailable(format!("Zoom Clips: {}", jstr(&v, &["errorMessage"]).unwrap_or_else(|| "clip not available".into())))
    })?;
    let mut f = if play.contains(".m3u8") { Format::hls("hls", &play) } else { Format::http("mp4", &play, "mp4") };
    if !cookies.is_empty() {
        // The CloudFront signature for the playlist and its segments.
        f = f.header("Cookie", &cookies.join("; "));
    }
    let ts = jnum(mi, &["createdTime"]).map(|t| (t / 1000.0) as i64);
    Ok(Extracted::Video(Media {
        id: id.into(),
        title: jstr(mi, &["mediaTopic"]).unwrap_or_else(|| id.into()),
        extractor: "zoom:clips".into(),
        webpage_url: format!("https://zoom.us/clips/share/{id}"),
        uploader: jstr(mi, &["ownerName"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jnum(mi, &["mediaDuration"]),
        view_count: ju64(r, &["statisticsInfo", "count"]),
        formats: vec![f],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds() {
        assert_eq!(
            kind("https://economist.zoom.us/rec/play/dUk_CNBETmZ5VA2BwEl-jjakPpJ3M1pcfVYAPRsoIbEByGsLjUZtaa4yCATQuOL3der8BlTwxQePl_j0.EImBkXzTIaPvdZO5"),
            Some(Kind::Rec(
                "https://economist.zoom.us/".into(),
                "play".into(),
                "dUk_CNBETmZ5VA2BwEl-jjakPpJ3M1pcfVYAPRsoIbEByGsLjUZtaa4yCATQuOL3der8BlTwxQePl_j0.EImBkXzTIaPvdZO5".into()
            ))
        );
        assert!(matches!(kind("https://us02web.zoom.us/rec/share/hkUk5Zxcga0nkyNGhVCRfzkA2gX_mzgS3LpTxEEWJz9Y_QpIQ4mZFOUx7KZRZDQA.9LGQBdqmDAYgiZ_8"), Some(Kind::Rec(_, t, _)) if t == "share"));
        assert_eq!(kind("https://zoom.us/clips/share/6YEG4i_qS0eiT7UH9zPeYw"), Some(Kind::Clip("6YEG4i_qS0eiT7UH9zPeYw".into())));
        assert_eq!(kind("https://zoom.us/j/123456"), None);
    }
}
