//! Loco live streams and past broadcasts (yt-dlp's Loco): `loco.com/streamers/<name>` (the channel's live stream)
//! and `loco.com/stream/<uid>` (a broadcast). The stream object (`liveStreamData`, `stream` or `liveStream`) sits in
//! the page's Next.js flight data; its `conf.hls` is the HLS master.
//!
//! yt-dlp also registers a device with Loco's API (with the web app's client secret) and calls the playback
//! authorization endpoint before playing. The HLS link plays without that, so dx only makes the authorization call
//! when `--cookies` carries a signed-in `access_token`, and ships no client secret.

use super::common::{next_flight, rx};
use crate::extract::util::{base64_decode, date_from_unix, jnum, jstr, json_at};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

fn parse(url: &str) -> Option<(bool, String)> {
    let c = rx(r"^https?://(?:www\.)?loco\.com/(streamers|stream)/([^/?#]+)").captures(url)?;
    Some((&c[1] == "streamers", c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    parse(url).is_some()
}

/// The first stream object in the flight data: an object under `liveStreamData`, `stream` or `liveStream` that has
/// a `conf.hls` link and whose `field` (when given) is the page's id: the broadcast's `uid`, or the streamer's
/// `alias`, rather than one of the other streams the page lists.
fn find_stream(flight: &str, want: Option<(&str, &str)>) -> Option<Value> {
    let mut best: Option<(usize, Value)> = None;
    for key in ["\"liveStreamData\":", "\"stream\":", "\"liveStream\":"] {
        for (at, _) in flight.match_indices(key) {
            if best.as_ref().is_some_and(|(b, _)| *b < at) {
                break;
            }
            let Some(v) = json_at(flight, at + key.len()) else { continue };
            if want.is_some_and(|(field, id)| !v[field].as_str().is_some_and(|x| x.eq_ignore_ascii_case(id))) {
                continue;
            }
            if v.is_object() && jstr(&v, &["conf", "hls"]).is_some_and(|h| h.starts_with("http")) {
                best = Some((at, v));
                break;
            }
        }
    }
    best.map(|(_, v)| v)
}

/// The `access_token` cookie for loco.com, when it is a JWT more than five minutes from expiry (never logged).
fn access_token(http: &Http) -> Option<String> {
    let header = http.cookie_header("https://loco.com/")?;
    let tok = header.split(';').find_map(|p| p.trim().strip_prefix("access_token="))?.to_string();
    let payload: Value = serde_json::from_slice(&base64_decode(tok.split('.').nth(1)?)?).ok()?;
    let exp = jnum(&payload, &["exp"])? as i64;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs() as i64;
    (exp - now >= 300).then_some(tok)
}

fn ms(v: &Value, k: &str) -> Option<i64> {
    jnum(v, &[k]).map(|t| (t / 1000.0) as i64)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (live, id) = parse(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(url, &[]).await?;
    let stream = find_stream(&next_flight(&html), Some((if live { "alias" } else { "uid" }, id.as_str()))).ok_or_else(|| {
        if live {
            ExtractError::unavailable(format!("Loco: {id} is not live right now"))
        } else {
            ExtractError::unavailable("Loco: no stream info on the page (removed or private)")
        }
    })?;
    let hls = jstr(&stream, &["conf", "hls"]).unwrap_or_default();
    if let (Some(tok), Some(uid)) = (access_token(http), jstr(&stream, &["uid"])) {
        let _ = http
            .get_text(&format!("https://drm.loco.com/v1/streams/playback/?stream_uid={}", crate::extract::util::enc(&uid)), &[("authorization", &tok)])
            .await;
    }
    let ts = ms(&stream, "started_at");
    Ok(Extracted::Video(Media {
        id,
        title: jstr(&stream, &["title"]).unwrap_or_else(|| "Loco stream".into()),
        extractor: "Loco".into(),
        webpage_url: url.into(),
        uploader_id: jstr(&stream, &["user_uid"]),
        channel: jstr(&stream, &["alias"]),
        description: jstr(&stream, &["description"]),
        view_count: jnum(&stream, &["total_views"]).map(|v| v as u64),
        like_count: jnum(&stream, &["likes"]).map(|v| v as u64),
        thumbnail: jstr(&stream, &["thumbnail_url_small"]).filter(|t| t.starts_with("http")),
        tags: stream["tags"].as_array().into_iter().flatten().filter_map(|t| t.as_str().map(str::to_string)).collect(),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: if live { None } else { jnum(&stream, &["duration"]) },
        is_live: Some(live),
        formats: vec![Format::hls("hls", &hls)],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_stream() {
        assert_eq!(parse("https://loco.com/streamers/teuzinfps"), Some((true, "teuzinfps".into())));
        assert_eq!(parse("https://loco.com/stream/c64916eb-10fb-46a9-9a19-8c4b7ed064e7"), Some((false, "c64916eb-10fb-46a9-9a19-8c4b7ed064e7".into())));
        assert!(!matches("https://loco.com/categories/gta"));
        let f = r#"{"stream":"Stream","streams":"Streams"}...{"ssrData":{"stream":{"uid":"c649","title":"PAULINHO","conf":{"hls":"https://api.loco.com/x/master.m3u8"},"tags":["GTA"]}}}"#;
        let s = find_stream(f, Some(("uid", "c649"))).unwrap();
        assert_eq!(s["uid"], "c649");
        let f = r#"{"liveStreamData":null,"allVODS":[{"uid":"bc76","conf":{"hls":"https://a/m.m3u8"}}]}"#;
        assert!(find_stream(f, None).is_none());
        assert!(find_stream(r#"{"stream":{"uid":"other","conf":{"hls":"https://a/o.m3u8"}}}"#, Some(("uid", "c649"))).is_none());
        let f = r#"{"liveStreamData":{"uid":"live1","alias":"Teuz","conf":{"hls":"https://a/live.m3u8"}},"stream":{"uid":"x","conf":{"hls":"https://a/x.m3u8"}}}"#;
        assert_eq!(find_stream(f, Some(("alias", "teuz"))).unwrap()["uid"], "live1");
    }
}
