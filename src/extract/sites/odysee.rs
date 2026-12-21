//! Odysee / LBRY (`odysee.com/@channel:c/name:x`, `odysee.com/name:claim`, `odysee.com/$/embed/...`, `lbry.tv/...`,
//! `lbry://...`) through the LBRY API proxy: the claim's metadata, the original upload and the HLS ladder.

use crate::extract::util::{date_from_unix, host, jnum, jstr, ju64, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::{json, Value};

const API: &str = "https://api.lbry.tv/api/v1/proxy";

pub fn matches(url: &str) -> bool {
    lbry_uri(url).is_some()
}

fn decode(s: &str) -> String {
    url::form_urlencoded::parse(format!("x={}", s.replace('+', "%2B")).as_bytes()).next().map(|(_, v)| v.into_owned()).unwrap_or_else(|| s.to_string())
}

/// The `lbry://` URI of the stream a link names.
fn lbry_uri(url: &str) -> Option<String> {
    let parts: Vec<String> = if let Some(rest) = url.strip_prefix("lbry://") {
        rest.split(['?', '#']).next()?.split('/').filter(|s| !s.is_empty()).map(str::to_string).collect()
    } else {
        if !matches!(host(url).as_str(), "odysee.com" | "lbry.tv") {
            return None;
        }
        let mut p = path_parts(url);
        if p.first().map(String::as_str) == Some("$") {
            if p.get(1).map(String::as_str) != Some("embed") {
                return None;
            }
            p.drain(..2);
            // `$/embed/<name>/<claim id>`.
            if p.len() == 2 && !p[0].starts_with('@') && p[1].chars().all(|c| c.is_ascii_hexdigit()) {
                return Some(format!("lbry://{}#{}", decode(&p[0]), p[1]));
            }
        }
        p
    };
    let parts: Vec<String> = parts.iter().map(|s| decode(s).replace(':', "#")).collect();
    match parts.as_slice() {
        [chan, name] if chan.starts_with('@') && !name.is_empty() => Some(format!("lbry://{chan}/{name}")),
        [name] if !name.starts_with('@') && name.contains('#') => Some(format!("lbry://{name}")),
        _ => None,
    }
}

async fn call(http: &Http, method: &str, params: Value) -> Result<Value> {
    let d = http.post_json(API, &json!({"jsonrpc": "2.0", "method": method, "params": params}), &[]).await?;
    if let Some(e) = d.get("error").filter(|e| !e.is_null()) {
        return Err(ExtractError::unavailable(format!("Odysee: {}", jstr(e, &["message"]).unwrap_or_else(|| e.to_string()))));
    }
    Ok(d["result"].clone())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let uri = lbry_uri(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let resolved = call(http, "resolve", json!({"urls": uri})).await?;
    let claim = resolved.get(&uri).cloned().unwrap_or(Value::Null);
    if let Some(e) = claim.get("error") {
        return Err(ExtractError::unavailable(format!("Odysee: {}", jstr(e, &["text"]).or_else(|| jstr(e, &["name"])).unwrap_or_else(|| "not found".into()))));
    }
    let claim_id = jstr(&claim, &["claim_id"]).ok_or_else(|| ExtractError::unavailable("Odysee: claim not found"))?;
    let v = &claim["value"];
    let stream_type = jstr(v, &["stream_type"]).unwrap_or_default();
    if stream_type != "video" && stream_type != "audio" {
        return Err(ExtractError::unavailable(format!("Odysee: this claim is not a video or audio ({})", if stream_type.is_empty() { "unknown" } else { &stream_type })));
    }
    if v.get("fee").is_some_and(|f| jnum(f, &["amount"]).unwrap_or(0.0) > 0.0) {
        return Err(ExtractError::login("Odysee: this video must be bought"));
    }
    let got = call(http, "get", json!({"uri": uri})).await?;
    let stream = jstr(&got, &["streaming_url"]).ok_or_else(|| ExtractError::unavailable("Odysee gave no stream link"))?;
    let mut formats = Vec::new();
    // A GET of the streaming link serves the uploaded file; the HLS ladder sits next to it under the stream's hash.
    let ext = jstr(v, &["source", "name"]).and_then(|n| n.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase())).filter(|e| e.len() <= 4).unwrap_or_else(|| "mp4".into());
    let mut orig = Format::http("original", &stream, &ext);
    orig.filesize = ju64(v, &["source", "size"]);
    orig.width = ju64(v, &["video", "width"]).map(|x| x as u32);
    orig.height = ju64(v, &["video", "height"]).map(|x| x as u32);
    orig.preference = Some(1);
    if stream_type == "audio" {
        orig = orig.audio_only("unknown");
    }
    formats.push(orig);
    if stream_type == "video" {
        if let (Some(sd), Some((base, _))) = (jstr(v, &["source", "sd_hash"]), stream.rsplit_once('/')) {
            formats.push(Format::hls("hls", &format!("{base}/{sd}/master.m3u8")));
        }
    }
    let duration = jnum(v, &[&stream_type, "duration"]);
    let ts = jnum(v, &["release_time"]).or_else(|| jnum(&claim, &["timestamp"])).map(|t| t as i64);
    let chan = &claim["signing_channel"];
    let name = jstr(&claim, &["name"]).unwrap_or_default();
    Ok(Extracted::Video(Media {
        id: claim_id.clone(),
        title: jstr(v, &["title"]).unwrap_or(name.clone()),
        extractor: "odysee".into(),
        webpage_url: format!("https://odysee.com/{name}:{claim_id}"),
        description: jstr(v, &["description"]),
        uploader: jstr(chan, &["value", "title"]).or_else(|| jstr(chan, &["name"])),
        uploader_id: jstr(chan, &["name"]),
        channel: jstr(chan, &["value", "title"]),
        channel_id: jstr(chan, &["claim_id"]),
        duration,
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        tags: v["tags"].as_array().map(|a| a.iter().filter_map(|t| t.as_str().map(str::to_string)).collect()).unwrap_or_default(),
        thumbnail: jstr(v, &["thumbnail", "url"]),
        formats,
        http_headers: [("Referer".to_string(), "https://odysee.com/".to_string())].into(),
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uris() {
        assert_eq!(
            lbry_uri("https://odysee.com/@BrodieRobertson:5/apple-is-tracking-everything-you-do-on:e").as_deref(),
            Some("lbry://@BrodieRobertson#5/apple-is-tracking-everything-you-do-on#e")
        );
        assert_eq!(lbry_uri("https://odysee.com/what-is-lbry:9").as_deref(), Some("lbry://what-is-lbry#9"));
        assert_eq!(
            lbry_uri("https://odysee.com/$/embed/apple-is-tracking/e6b46b4ae2bb25c67915dad71ac5d202e47dba25").as_deref(),
            Some("lbry://apple-is-tracking#e6b46b4ae2bb25c67915dad71ac5d202e47dba25")
        );
        assert_eq!(lbry_uri("https://odysee.com/@ScammerRevolts:b0/I-SYSKEY'D-THE-SAME-SCAMMERS-3-TIMES!:b").as_deref(), Some("lbry://@ScammerRevolts#b0/I-SYSKEY'D-THE-SAME-SCAMMERS-3-TIMES!#b"));
        assert_eq!(lbry_uri("https://odysee.com/@BrodieRobertson:5"), None);
        assert_eq!(lbry_uri("https://odysee.com/$/discover"), None);
    }
}
