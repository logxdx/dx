//! Cisco Webex recordings (`<site>.webex.com/recordingservice/sites/<site>/recording/<id>`, `webappng/...`, and the
//! old `ldr.php?RCID=` links): the stream (and, when the host allows it, the MP4/MP3 downloads) from the recording
//! service API. Password-protected recordings answer LOGIN_REQUIRED (dx has no --video-password).

use crate::extract::util::{date_from_unix, jnum, jstr, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use regex::Regex;

fn url_re() -> &'static Regex {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(https?://([^/#?]*)\.webex\.com/(?:([^/#?]*)/(?:ldr|lsr)\.php\?(?:[^#]*&)*RCID=([0-9a-f]{32})|(?:recordingservice|webappng)/sites/([^/#?]*)/recording/(?:playback/|play/)?([0-9a-f]{32})))",
        )
        .unwrap()
    })
}

struct Parts {
    subdomain: String,
    site: String,
    rcid: Option<String>,
    id: Option<String>,
}

fn parts(url: &str) -> Option<Parts> {
    let c = url_re().captures(url)?;
    if c.get(0)?.start() != 0 {
        return None;
    }
    Some(Parts {
        subdomain: c[2].to_string(),
        site: c.get(3).or(c.get(5))?.as_str().to_string(),
        rcid: c.get(4).map(|m| m.as_str().to_string()),
        id: c.get(6).map(|m| m.as_str().to_string()),
    })
}

pub fn matches(url: &str) -> bool {
    parts(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let mut p = parts(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let mut url = url.to_string();
    if p.rcid.is_some() {
        let (_, page) = http.get_text(&url, &[]).await?;
        url = url_re().captures(&page).map(|c| c[1].to_string()).ok_or_else(|| ExtractError::parse("Webex: no recording link on the RCID page"))?;
    }
    // Short links redirect to the recording's own address.
    if let Ok((final_url, _, _)) = http.probe(&url, &[]).await {
        if parts(&final_url).is_some_and(|x| x.id.is_some()) {
            url = final_url;
        }
    }
    p = parts(&url).ok_or_else(|| ExtractError::unsupported(&url))?;
    let id = p.id.ok_or_else(|| ExtractError::parse("Webex: no recording id"))?;
    let api = format!(
        "https://{}.webex.com/webappng/api/v1/recordings/{id}/stream?siteurl={}",
        p.subdomain,
        crate::extract::util::enc(&p.site)
    );
    let (status, s) = http.get_json_status(&api, &[("Accept", "application/json")]).await?;
    match status {
        403 => {
            let code = s["code"].as_i64().unwrap_or(0);
            return Err(match code {
                53004 => ExtractError::login("Webex: this recording needs a signed-in account; pass --cookies"),
                53005 => ExtractError::login("Webex: this recording is protected by a password, which dx can't send (no --video-password)"),
                _ => ExtractError::unavailable(format!("Webex said: {code} - {}", jstr(&s, &["message"]).unwrap_or_default())),
            });
        }
        429 => return Err(ExtractError::blocked("webex.com")),
        404 => return Err(ExtractError::unavailable("Webex: recording not found")),
        s if s >= 400 => return Err(ExtractError::new("HTTP_STATUS", format!("Webex API answered {s}"))),
        _ => {}
    }
    let rid = jstr(&s, &["recordUUID"]).unwrap_or(id);
    let mut formats = Vec::new();
    if let Some(u) = jstr(&s, &["fallbackPlaySrc"]) {
        let mut f = Format::http("video", &u, "mp4");
        f.vcodec = Some("avc1.640028".into());
        f.acodec = Some("mp4a.40.2".into());
        formats.push(f);
    }
    if s["preventDownload"].as_bool() == Some(false) {
        let di = &s["downloadRecordingInfo"]["downloadInfo"];
        if let Some(u) = jstr(di, &["mp4URL"]) {
            let mut f = Format::http("video-download", &u, "mp4");
            f.vcodec = Some("avc1.640028".into());
            f.acodec = Some("mp4a.40.2".into());
            f.preference = Some(1);
            formats.push(f);
        }
        if let Some(u) = jstr(di, &["audioURL"]) {
            formats.push(Format::http("audio", &u, "mp3").audio_only("mp3"));
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Webex: the recording has no playable stream"));
    }
    let ts = jstr(&s, &["createTime"]).and_then(|t| unix_from_iso(&t));
    Ok(Extracted::Video(Media {
        id: rid.clone(),
        title: jstr(&s, &["recordName"]).unwrap_or_else(|| rid.clone()),
        extractor: "ciscowebex".into(),
        webpage_url: format!("https://{}.webex.com/recordingservice/sites/{}/recording/playback/{rid}", p.subdomain, p.site),
        description: jstr(&s, &["description"]),
        uploader: jstr(&s, &["ownerDisplayName"]),
        uploader_id: jstr(&s, &["ownerUserName"]).or_else(|| jstr(&s, &["ownerId"])),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jnum(&s, &["duration"]).map(|d| d / 1000.0),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        let p = parts("https://demosubdomain.webex.com/demositeurl/ldr.php?RCID=e58e803bc0f766bb5f6376d2e86adb5b").unwrap();
        assert_eq!((p.subdomain.as_str(), p.site.as_str(), p.rcid.as_deref()), ("demosubdomain", "demositeurl", Some("e58e803bc0f766bb5f6376d2e86adb5b")));
        assert!(parts("http://demosubdomain.webex.com/demositeurl/lsr.php?RCID=bc04b4a7b5ea2cc3a493d5ae6aaff5d7").is_some());
        let p = parts("https://demosubdomain.webex.com/recordingservice/sites/demositeurl/recording/88e7a42f7b19f5b423c54754aecc2ce9/playback").unwrap();
        assert_eq!(p.id.as_deref(), Some("88e7a42f7b19f5b423c54754aecc2ce9"));
        assert!(parts("https://x.webex.com/webappng/sites/x/recording/play/88e7a42f7b19f5b423c54754aecc2ce9").is_some());
        assert!(parts("https://www.webex.com/").is_none());
    }
}
