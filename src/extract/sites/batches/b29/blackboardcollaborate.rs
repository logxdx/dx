//! Blackboard Collaborate recordings (`<region>[-lti].bbcollab.com/collab/ui/session/playback/load/<id>`,
//! `<region>.bbcollab.com/recording/<id>`) through the recordings API: with the link's `authToken` the secure data,
//! else the public data; the MP4 streams, subtitles and chat transcripts (as `live_chat`). Launch links
//! (`<region>.bbcollab.com/launch/<token>`) are followed to the recording they open. Recordings shared only inside a
//! course answer LOGIN_REQUIRED.

use super::common::re;
use crate::extract::util::{base64_decode, date_from_unix, jnum, jstr, query_param, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

#[derive(Debug, PartialEq)]
enum Page {
    /// (region, recording id).
    Recording(String, String),
    /// (launch token).
    Launch(String),
}

fn page(url: &str) -> Option<Page> {
    static REC: OnceLock<regex::Regex> = OnceLock::new();
    static LAUNCH: OnceLock<regex::Regex> = OnceLock::new();
    if let Some(c) = re(&REC, r"^https?://([a-z]+)(?:-lti)?\.bbcollab\.com/(?:collab/ui/session/playback/load|recording)/([^/?#]+)").captures(url) {
        return Some(Page::Recording(c[1].to_string(), c[2].to_string()));
    }
    re(&LAUNCH, r"^https?://[a-z]+\.bbcollab\.com/launch/([^/?#]+)").captures(url).map(|c| Page::Launch(c[1].to_string()))
}

pub fn matches(url: &str) -> bool {
    page(url).is_some()
}

/// The recording a launch token opens (`resourceAccessTicket.resourceId` of its JWT payload).
fn launch_resource(token: &str) -> Option<String> {
    let payload = base64_decode(token.split('.').nth(1)?)?;
    let v: Value = serde_json::from_slice(&payload).ok()?;
    jstr(&v, &["resourceAccessTicket", "resourceId"])
}

fn parse(info: &Value, extra: &Value, id: &str, url: &str) -> Result<Media> {
    let size = jnum(extra, &["storageSize"]).map(|n| n as u64);
    let mut formats = Vec::new();
    for (i, s) in info["extStreams"].as_array().into_iter().flatten().enumerate() {
        let Some(u) = jstr(s, &["streamUrl"]).filter(|u| u.starts_with("http")) else { continue };
        let ext = jstr(s, &["contentType"]).and_then(|m| crate::extract::util::mime_ext(&m).map(str::to_string)).unwrap_or_else(|| "mp4".into());
        let mut f = Format::http(&format!("{ext}-{i}"), &u, &ext);
        f.filesize = size;
        formats.push(f);
    }
    if formats.is_empty() {
        if let Some(u) = jstr(info, &["streams", "WEB"]) {
            formats.push(Format::http("web", &u, "mp4"));
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Blackboard Collaborate: this recording has no stream (still processing?)"));
    }
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for s in info["subtitles"].as_array().into_iter().flatten() {
        let Some(u) = jstr(s, &["url"]) else { continue };
        let ext = crate::extract::util::url_ext(&u).unwrap_or_else(|| "vtt".into());
        subtitles.entry(jstr(s, &["lang"]).unwrap_or_else(|| "und".into())).or_default().push(Subtitle { url: u, ext, name: jstr(s, &["label"]) });
    }
    for c in info["chats"].as_array().into_iter().flatten() {
        if let Some(u) = jstr(c, &["url"]) {
            subtitles.entry("live_chat".into()).or_default().push(Subtitle { url: u, ext: "json".into(), name: None });
        }
    }
    let ts = jstr(info, &["created"]).and_then(|t| unix_from_iso(&t));
    Ok(Media {
        id: id.to_string(),
        title: jstr(info, &["name"]).unwrap_or_else(|| id.to_string()),
        extractor: "BlackboardCollaborate".into(),
        webpage_url: url.to_string(),
        duration: jnum(info, &["duration"]).map(|d| d / 1000.0),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        view_count: jnum(extra, &["playbackCount"]).map(|n| n as u64),
        formats,
        subtitles,
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match page(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Page::Launch(token) => {
            launch_resource(&token).ok_or_else(|| ExtractError::parse("Blackboard Collaborate: unreadable launch token"))?;
            let (final_url, _) = http.get_text(url, &[]).await.map_err(|e| match e.code {
                "HTTP_FORBIDDEN" | "NOT_FOUND" => ExtractError::unavailable("Blackboard Collaborate: this launch link has expired"),
                _ => e,
            })?;
            match page(&final_url) {
                Some(Page::Recording(..)) => Ok(Extracted::Url { url: final_url }),
                _ => Err(ExtractError::unavailable("Blackboard Collaborate: the launch link didn't open a recording (expired?)")),
            }
        }
        Page::Recording(region, id) => {
            let api = format!("https://{region}.bbcollab.com/collab/api/csa/recordings/{id}");
            if let Some(token) = query_param(url, "authToken") {
                let auth = format!("Bearer {token}");
                let (status, info) = http.get_json_status(&format!("{api}/data/secure"), &[("Authorization", &auth)]).await?;
                if status < 400 && info.is_object() {
                    let extra = match http.get_json_status(&api, &[("Authorization", &auth)]).await {
                        Ok((s, v)) if s < 400 => v,
                        _ => Value::Null,
                    };
                    return Ok(Extracted::Video(parse(&info, &extra, &id, url)?));
                }
            }
            let (status, info) = http.get_json_status(&format!("{api}/data"), &[]).await?;
            match status {
                200..=299 => Ok(Extracted::Video(parse(&info, &Value::Null, &id, url)?)),
                401 | 403 | 404 => {
                    let msg = jstr(&info, &["errorMessage"]).unwrap_or_default();
                    Err(ExtractError::login(format!(
                        "Blackboard Collaborate: {msg} Open the recording from its course (the link then carries an authToken) and pass that link"
                    )))
                }
                s => Err(ExtractError::new("HTTP_STATUS", format!("Blackboard Collaborate answered {s}"))),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(
            page("https://us-lti.bbcollab.com/collab/ui/session/playback/load/0a633b6a88824deb8c918f470b22b256"),
            Some(Page::Recording("us".into(), "0a633b6a88824deb8c918f470b22b256".into()))
        );
        assert_eq!(page("https://eu.bbcollab.com/recording/f83be390ecff46c0bf7dccb9dddcf5f6"), Some(Page::Recording("eu".into(), "f83be390ecff46c0bf7dccb9dddcf5f6".into())));
        let t = "eyJhbGciOiJIUzI1NiJ9.eyJpc3MiOiJiYkNvbGxhYkFwaSIsInN1YiI6ImJiQ29sbGFiQXBpIiwiZXhwIjoxNzQwNDE2NDgzLCJpYXQiOjE3NDA0MTYxODMsInJlc291cmNlQWNjZXNzVGlja2V0Ijp7InJlc291cmNlSWQiOiI3MzI4YzRjZTNmM2U0ZTcwYmY3MTY3N2RkZTgzMzk2NSIsImNvbnN1bWVySWQiOiJhM2Q3NGM0Y2QyZGU0MGJmODFkMjFlODNlMmEzNzM5MCIsInR5cGUiOiJSRUNPUkRJTkciLCJyZXN0cmljdGlvbiI6eyJ0eXBlIjoiVElNRSIsImV4cGlyYXRpb25Ib3VycyI6MCwiZXhwaXJhdGlvbk1pbnV0ZXMiOjUsIm1heFJlcXVlc3RzIjotMX0sImRpc3Bvc2l0aW9uIjoiTEFVTkNIIiwibGF1bmNoVHlwZSI6bnVsbCwibGF1bmNoQ29tcG9uZW50IjpudWxsLCJsYXVuY2hQYXJhbUtleSI6bnVsbH19.xuELw4EafEwUMoYcCHidGn4Tw9O1QCbYHzYGJUl0kKk";
        assert_eq!(page(&format!("https://au.bbcollab.com/launch/{t}")), Some(Page::Launch(t.into())));
        assert_eq!(launch_resource(t).as_deref(), Some("7328c4ce3f3e4e70bf71677dde833965"));
    }

    #[test]
    fn data() {
        let v = serde_json::json!({"name": "Meeting - Azerbaycanca erize formasi", "duration": 880000, "created": "2022-12-16T07:47:48.507Z",
            "extStreams": [{"streamUrl": "https://cdn/x.mp4?Expires=1", "contentType": "video/mp4"}], "subtitles": [], "chats": [{"url": "https://cdn/chat.json"}]});
        let m = parse(&v, &serde_json::json!({"storageSize": 1234}), "4bde", "https://u").unwrap();
        assert_eq!(m.title, "Meeting - Azerbaycanca erize formasi");
        assert_eq!((m.formats[0].ext.as_str(), m.formats[0].filesize), ("mp4", Some(1234)));
        assert_eq!(m.duration, Some(880.0));
        assert_eq!(m.subtitles["live_chat"].len(), 1);
    }
}
