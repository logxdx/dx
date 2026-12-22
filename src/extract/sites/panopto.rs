//! Panopto sessions shared publicly (`<site>.hosted.panopto.com/Panopto/Pages/Viewer.aspx?id=<uuid>`,
//! `.../Embed.aspx?id=`, any `*.panopto.com|eu` host) through the viewer's `DeliveryInfo` call: the "podcast" stream
//! (all cameras and screens mixed into one video) first, then each separate stream. Playlists (`?pid=`) list their
//! sessions. Sessions limited to signed-in viewers answer LOGIN_REQUIRED (use --cookies from a browser session).
//! Pages with a Panopto iframe are sent here by `generic`.

use crate::extract::util::{enc, host, jnum, jstr, query_param, unsmuggle_referer};
use crate::extract::{Chapter, Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Thumbnail};
use serde_json::Value;

pub fn matches(url: &str) -> bool {
    parse_ref(url).is_some()
}

enum Ref {
    Session { base: String, id: String },
    Playlist { base: String, id: String },
}

fn is_uuid(s: &str) -> bool {
    s.len() == 36 && s.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
}

fn parse_ref(url: &str) -> Option<Ref> {
    let h = host(url);
    if !(h.ends_with(".panopto.com") || h.ends_with(".panopto.eu")) {
        return None;
    }
    let u = url::Url::parse(url).ok()?;
    let path = u.path().to_ascii_lowercase();
    let page = path.strip_prefix("/panopto/pages/")?;
    if !matches!(page, "viewer.aspx" | "embed.aspx") {
        return None;
    }
    let base = format!("{}://{}/Panopto", u.scheme(), u.host_str()?);
    if let Some(pid) = query_param(url, "pid").filter(|p| is_uuid(p)) {
        if query_param(url, "id").is_none() {
            return Some(Ref::Playlist { base, id: pid });
        }
    }
    let id = query_param(url, "id").filter(|i| is_uuid(i))?;
    Some(Ref::Session { base, id })
}

fn check(v: &Value) -> Result<()> {
    match v.get("ErrorCode").and_then(Value::as_i64) {
        None => Ok(()),
        Some(2) => Err(ExtractError::login("Panopto: this session is only for signed-in viewers (pass --cookies)")),
        Some(_) => Err(ExtractError::unavailable(format!(
            "Panopto: {}",
            jstr(v, &["ErrorMessage"]).unwrap_or_else(|| "the session is not available".into())
        ))),
    }
}

/// The formats of a `PodcastStreams`/`Streams` list.
fn stream_formats(streams: &Value, prefix: &str, preference: i32) -> Vec<Format> {
    let mut out = Vec::new();
    for (i, s) in streams.as_array().into_iter().flatten().enumerate() {
        let Some(u) = jstr(s, &["StreamUrl"]).or_else(|| jstr(s, &["StreamHttpUrl"])).filter(|u| u.starts_with("http")) else { continue };
        let kind = jstr(s, &["ViewerMediaFileTypeName"]).unwrap_or_default();
        let tag = jstr(s, &["Tag"]).filter(|t| !t.is_empty());
        let id = format!("{prefix}{}{}", if i > 0 { format!("{i}-") } else { String::new() }, tag.clone().unwrap_or_else(|| kind.clone()));
        let mut f = if kind == "hls" || u.contains(".m3u8") { Format::hls(&id, &u) } else { Format::http(&id, &u, if kind.is_empty() { "mp4" } else { &kind }) };
        f.format_note = tag.map(|t| match t.as_str() {
            "DV" => "camera".to_string(),
            "SS" | "OBJECT" => "screen".to_string(),
            _ => t,
        });
        f.preference = Some(preference);
        out.push(f);
    }
    out
}

fn chapters(delivery: &Value) -> Vec<Chapter> {
    let mut out: Vec<Chapter> = Vec::new();
    for t in delivery["Timestamps"].as_array().into_iter().flatten() {
        let (Some(start), Some(title)) = (jnum(t, &["Time"]), jstr(t, &["Caption"]).filter(|c| !c.is_empty())) else { continue };
        if let Some(prev) = out.last_mut().filter(|p| p.end_time <= p.start_time) {
            prev.end_time = start;
        }
        let end = jnum(t, &["Duration"]).filter(|d| *d > 0.0).map(|d| start + d).unwrap_or(start);
        out.push(Chapter { start_time: start, end_time: end, title });
    }
    if let (Some(last), Some(d)) = (out.last_mut().filter(|p| p.end_time <= p.start_time), jnum(delivery, &["Duration"])) {
        last.end_time = d;
    }
    out.retain(|c| c.end_time > c.start_time);
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (url, _) = unsmuggle_referer(url);
    let headers = [("Accept", "application/json")];
    match parse_ref(&url).ok_or_else(|| ExtractError::unsupported(&url))? {
        Ref::Playlist { base, id } => {
            let pl = http.get_json(&format!("{base}/Api/Playlists/{id}"), &headers).await?;
            check(&pl)?;
            let list_id = jstr(&pl, &["SessionListId"]).ok_or_else(|| ExtractError::parse("Panopto: playlist without a session list"))?;
            let items = http
                .get_json(&format!("{base}/Api/SessionLists/{list_id}?collections[0].maxCount=500&collections[0].name=items"), &headers)
                .await?;
            check(&items)?;
            let entries = items["Items"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|i| jstr(i, &["TypeName"]).is_none_or(|t| t == "Session"))
                .filter_map(|i| {
                    Some(Entry {
                        url: jstr(i, &["ViewerUri"])?,
                        id: jstr(i, &["Id"]),
                        title: jstr(i, &["Name"]),
                        duration: jnum(i, &["Duration"]),
                        uploader: None,
                    })
                })
                .collect();
            Ok(Extracted::Playlist(Playlist {
                id: id.clone(),
                title: jstr(&pl, &["Name"]).unwrap_or(id),
                extractor: "panopto:playlist".into(),
                webpage_url: url.clone(),
                uploader: None,
                entries,
            }))
        }
        Ref::Session { base, id } => {
            let api = format!(
                "{base}/Pages/Viewer/DeliveryInfo.aspx?deliveryId={}&invocationId=&isLiveNotes=false&refreshAuthCookie=true&isActiveBroadcast=false&isEditing=false&isKollectiveAgentInstalled=false&isEmbed=false&responseType=json",
                enc(&id)
            );
            let (_, body) = http.get_text(&api, &headers).await?;
            let info: Value = serde_json::from_str(&body).map_err(|_| {
                let title = crate::extract::util::html_title(&body).unwrap_or_default();
                ExtractError::unavailable(format!("Panopto answered with a web page instead of the session ({})", title.trim()))
            })?;
            check(&info)?;
            let d = &info["Delivery"];
            if d.get("IsActiveBroadcast").and_then(Value::as_bool) == Some(true) {
                return Err(ExtractError::unavailable("Panopto: this session is a live broadcast, which dx doesn't record"));
            }
            let mut formats = stream_formats(&d["PodcastStreams"], "podcast-", 0);
            formats.extend(stream_formats(&d["Streams"], "stream-", -10));
            if formats.is_empty() {
                return Err(ExtractError::unavailable("Panopto: the session has no playable stream"));
            }
            let thumb = format!("{base}/Services/FrameGrabber.svc/FrameRedirect?objectId={id}&mode=Delivery");
            // `SessionStartTime` counts seconds from year 1601 (Windows file time / 10^7), give or take a fixed shift.
            let ts = jnum(d, &["SessionStartTime"]).map(|t| t as i64 - 11_640_000_000).filter(|t| *t > 0);
            Ok(Extracted::Video(Media {
                id: id.clone(),
                title: jstr(d, &["SessionName"]).unwrap_or_else(|| id.clone()),
                extractor: "panopto".into(),
                webpage_url: format!("{base}/Pages/Viewer.aspx?id={id}"),
                description: jstr(d, &["SessionAbstract"]).filter(|s| !s.trim().is_empty()),
                uploader: jstr(d, &["OwnerDisplayName"]).filter(|s| !s.is_empty()),
                uploader_id: jstr(d, &["OwnerId"]),
                channel: jstr(d, &["SessionGroupLongName"]).or_else(|| jstr(d, &["SessionGroupShortName"])),
                channel_id: jstr(d, &["SessionGroupPublicID"]),
                duration: jnum(d, &["Duration"]),
                timestamp: ts,
                upload_date: ts.map(crate::extract::util::date_from_unix),
                tags: d["Tags"].as_array().map(|a| a.iter().filter_map(|t| jstr(t, &["Content"])).collect()).unwrap_or_default(),
                chapters: chapters(d),
                thumbnail: Some(thumb.clone()),
                thumbnails: vec![Thumbnail { url: thumb, width: None, height: None }],
                formats,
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
    fn refs_and_streams() {
        let s = "26b3ae9e-4a48-4dcc-96ba-0befba08a0fb";
        let Some(Ref::Session { base, id }) = parse_ref(&format!("https://demo.hosted.panopto.com/Panopto/Pages/Viewer.aspx?id={s}")) else { panic!() };
        assert_eq!((base.as_str(), id.as_str()), ("https://demo.hosted.panopto.com/Panopto", s));
        assert!(matches!(parse_ref(&format!("https://unisa.au.panopto.com/Panopto/Pages/Embed.aspx?id={s}&autoplay=true")), Some(Ref::Session { .. })));
        assert!(matches!(parse_ref(&format!("https://ucc.cloud.panopto.eu/Panopto/Pages/Viewer.aspx?pid={s}")), Some(Ref::Playlist { .. })));
        assert!(parse_ref("https://demo.hosted.panopto.com/Panopto/Pages/Sessions/List.aspx").is_none());
        assert!(parse_ref(&format!("https://example.com/Panopto/Pages/Viewer.aspx?id={s}")).is_none());
        let d = json!({"PodcastStreams":[{"StreamUrl":"https://cf/x.mp4?a=1","ViewerMediaFileTypeName":"mp4","Tag":null}],
            "Streams":[{"StreamUrl":"https://cf/y.hls/master.m3u8","ViewerMediaFileTypeName":"hls","Tag":"DV"}],
            "Timestamps":[{"Time":0,"Caption":"Intro"},{"Time":30.5,"Caption":"Demo"}],"Duration":88.2});
        let mut f = stream_formats(&d["PodcastStreams"], "podcast-", 0);
        f.extend(stream_formats(&d["Streams"], "stream-", -10));
        assert_eq!(f[0].format_id, "podcast-mp4");
        assert_eq!(f[1].format_id, "stream-DV");
        assert_eq!(f[1].protocol, crate::extract::Protocol::M3u8);
        assert_eq!(f[1].format_note.as_deref(), Some("camera"));
        let c = chapters(&d);
        assert_eq!(c.len(), 2);
        assert_eq!((c[0].end_time, c[1].end_time), (30.5, 88.2));
        assert!(check(&json!({"ErrorCode":2})).unwrap_err().code == "LOGIN_REQUIRED");
    }
}
