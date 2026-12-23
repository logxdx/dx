//! LBRY / Odysee, as yt-dlp's LBRY extractors, through the LBRY API proxy: a channel's uploads
//! (`odysee.com/@<channel>[:<claim>]`, `lbry://@<channel>#<claim>`), a playlist (`odysee.com/$/playlist/<id>`,
//! `$/list/<id>`) and the stream shapes dx's own Odysee extractor leaves (`$/download/<name>/<claim>`,
//! `$/embed/@<channel>/<name>`, a name without a claim id, livestreams). Channel lists honour the site's
//! `?order=new|top|trending`, `content=`, `duration=`, `language=` and `fee_amount=` options. `--cookies` with
//! Odysee's `auth_token` sign the API calls in.

use super::common::{media, rx};
use crate::extract::util::{date_from_unix, host, jnum, jstr, ju64, path_parts, query_param};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Playlist, Result};
use serde_json::{json, Value};

const API: &str = "https://api.lbry.tv/api/v1/proxy";
const PAGE: usize = 50;

#[derive(Debug, PartialEq)]
enum Kind {
    /// An `lbry://` URI (without the scheme) of a stream.
    Stream(String),
    /// An `lbry://` URI (without the scheme) of a channel.
    Channel(String),
    Playlist(String),
}

fn decode(s: &str) -> String {
    url::form_urlencoded::parse(format!("x={}", s.replace('+', "%2B")).as_bytes()).next().map(|(_, v)| v.into_owned()).unwrap_or_else(|| s.to_string())
}

fn is_claim(s: &str) -> bool {
    !s.is_empty() && s.len() <= 40 && s.chars().all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
}

/// `name` or `name:claim`/`name#claim` (a claim id of up to 40 hex digits).
fn opt_claim(s: &str) -> bool {
    let (name, claim) = match s.split_once([':', '#']) {
        Some((n, c)) => (n, Some(c)),
        None => (s, None),
    };
    !name.is_empty() && !name.contains(['$', '@', ':', '/', '?', '#', '&']) && claim.is_none_or(is_claim)
}

fn kind(url: &str) -> Option<Kind> {
    let parts: Vec<String> = if let Some(rest) = url.strip_prefix("lbry://") {
        rest.split('?').next()?.split('/').filter(|s| !s.is_empty()).map(str::to_string).collect()
    } else {
        if !matches!(host(url).as_str(), "odysee.com" | "lbry.tv") {
            return None;
        }
        path_parts(url).iter().map(|p| decode(p)).collect()
    };
    let p: Vec<&str> = parts.iter().map(String::as_str).collect();
    match p.as_slice() {
        ["$", "playlist" | "list", id] if id.chars().all(|c| c.is_ascii_hexdigit() || c == '-') => Some(Kind::Playlist(id.to_string())),
        ["$", "download" | "embed", name, claim] if !name.starts_with('@') && opt_claim(name) && !name.contains([':', '#']) && is_claim(claim) => {
            Some(Kind::Stream(format!("{name}#{claim}")))
        }
        ["$", "download" | "embed", rest @ ..] => stream_of(rest),
        [chan] if chan.starts_with('@') && opt_claim(&chan[1..]) => Some(Kind::Channel(chan.replace(':', "#"))),
        rest if !rest.first().is_some_and(|f| f.starts_with('$')) => stream_of(rest),
        _ => None,
    }
}

fn stream_of(p: &[&str]) -> Option<Kind> {
    match p {
        [chan, name] if chan.starts_with('@') && opt_claim(&chan[1..]) && opt_claim(name) => Some(Kind::Stream(format!("{chan}/{name}").replace(':', "#"))),
        [name] if !name.starts_with('@') && opt_claim(name) => Some(Kind::Stream(name.replace(':', "#"))),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

async fn call(http: &Http, method: &str, params: Value) -> Result<Value> {
    let token = http
        .cookie_header("https://odysee.com/")
        .and_then(|c| c.split("; ").find_map(|kv| kv.strip_prefix("auth_token=").map(str::to_string)));
    let mut headers = vec![];
    if let Some(t) = &token {
        headers.push(("x-lbry-auth-token", t.as_str()));
    }
    let d = http.post_json(API, &json!({"jsonrpc": "2.0", "method": method, "params": params}), &headers).await?;
    if let Some(e) = d.get("error").filter(|e| !e.is_null()) {
        return Err(ExtractError::unavailable(format!("LBRY said: {}", jstr(e, &["message"]).unwrap_or_else(|| e.to_string()))));
    }
    Ok(d["result"].clone())
}

async fn resolve(http: &Http, uri: &str) -> Result<Value> {
    let r = call(http, "resolve", json!({"urls": uri})).await?;
    let claim = r.get(uri).cloned().unwrap_or(Value::Null);
    if let Some(e) = claim.get("error") {
        return Err(ExtractError::unavailable(format!("LBRY: {}", jstr(e, &["text"]).or_else(|| jstr(e, &["name"])).unwrap_or_else(|| "not found".into()))));
    }
    if claim.get("claim_id").is_none() {
        return Err(ExtractError::unavailable("LBRY: claim not found"));
    }
    Ok(claim)
}

fn permanent(name: &str, claim_id: &str) -> String {
    format!("https://odysee.com/{name}:{claim_id}")
}

/// claim_search parameters for a list, from the page's own query options.
fn list_params(url: &str, claim: Value) -> Value {
    let q = |k: &str| query_param(url, k);
    let order = match q("order").as_deref() {
        Some("top") => json!(["effective_amount"]),
        Some("trending") => json!(["trending_group", "trending_mixed"]),
        _ => json!(["release_time"]),
    };
    let types = match q("content").as_deref() {
        Some(c @ ("audio" | "video")) => json!([c]),
        _ => json!(["video", "audio"]),
    };
    let mut p = json!({
        "fee_amount": q("fee_amount").unwrap_or_else(|| ">=0".into()),
        "order_by": order,
        "claim_type": "stream",
        "stream_types": types,
        "no_totals": true,
        "page_size": PAGE,
    });
    match q("duration").as_deref() {
        Some("long") => p["duration"] = json!(">=1200"),
        Some("short") => p["duration"] = json!("<=240"),
        _ => {}
    }
    if let Some(l) = q("language").filter(|l| l != "all") {
        p["any_languages"] = if l == "en" { json!(["en", "none"]) } else { json!([l]) };
    }
    if let (Some(a), Some(b)) = (p.as_object_mut(), claim.as_object()) {
        for (k, v) in b {
            a.insert(k.clone(), v.clone());
        }
    }
    p
}

async fn list_entries(http: &Http, params: Value) -> Result<Vec<Entry>> {
    let mut out = Vec::new();
    for page in 1..=400 {
        let mut p = params.clone();
        p["page"] = json!(page);
        let r = call(http, "claim_search", p).await?;
        let items = r["items"].as_array().cloned().unwrap_or_default();
        for it in &items {
            let (Some(name), Some(id)) = (jstr(it, &["name"]), jstr(it, &["claim_id"])) else { continue };
            let st = jstr(it, &["value", "stream_type"]).unwrap_or_default();
            out.push(Entry {
                url: permanent(&name, &id),
                id: Some(id),
                title: jstr(it, &["value", "title"]),
                duration: jnum(it, &["value", &st, "duration"]),
                uploader: jstr(it, &["signing_channel", "value", "title"]).or_else(|| jstr(it, &["signing_channel", "name"])),
            });
        }
        if items.len() < PAGE {
            break;
        }
    }
    Ok(out)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Channel(c) => {
            let claim = resolve(http, &format!("lbry://{c}")).await?;
            let id = jstr(&claim, &["claim_id"]).unwrap_or_default();
            let entries = list_entries(http, list_params(url, json!({"channel_ids": [id]}))).await?;
            let name = jstr(&claim, &["name"]).unwrap_or_else(|| c.clone());
            Ok(Extracted::Playlist(Playlist {
                id: id.clone(),
                title: jstr(&claim, &["value", "title"]).unwrap_or(name.clone()),
                extractor: "lbry:channel".into(),
                webpage_url: permanent(&name, &id),
                uploader: jstr(&claim, &["value", "title"]),
                entries,
            }))
        }
        Kind::Playlist(id) => {
            let r = call(http, "claim_search", json!({"claim_ids": [id], "no_totals": true, "page": 1, "page_size": PAGE})).await?;
            let pl = r["items"].get(0).cloned().ok_or_else(|| ExtractError::unavailable("LBRY: no such playlist"))?;
            let claims: Vec<Value> = pl["value"]["claims"].as_array().cloned().unwrap_or_default();
            // The playlist's order, not claim_search's.
            let mut entries = if claims.is_empty() { Vec::new() } else { list_entries(http, list_params(url, json!({"claim_ids": claims}))).await? };
            let order: Vec<&str> = claims.iter().filter_map(Value::as_str).collect();
            entries.sort_by_key(|e| e.id.as_deref().and_then(|i| order.iter().position(|o| *o == i)).unwrap_or(usize::MAX));
            Ok(Extracted::Playlist(Playlist {
                id: id.clone(),
                title: jstr(&pl, &["value", "title"]).unwrap_or(id.clone()),
                extractor: "lbry:playlist".into(),
                webpage_url: format!("https://odysee.com/$/playlist/{id}"),
                uploader: jstr(&pl, &["signing_channel", "value", "title"]),
                entries,
            }))
        }
        Kind::Stream(s) => stream(http, url, &s).await,
    }
}

async fn stream(http: &Http, url: &str, display: &str) -> Result<Extracted> {
    let uri = format!("lbry://{display}");
    let claim = resolve(http, &uri).await?;
    let v = &claim["value"];
    let st = jstr(v, &["stream_type"]).unwrap_or_default();
    let referer = [("Referer", "https://odysee.com/")];
    let (id, is_live, mut formats) = if st == "video" || st == "audio" {
        if v.get("fee").is_some_and(|f| jnum(f, &["amount"]).unwrap_or(0.0) > 0.0) {
            return Err(ExtractError::login("Odysee: this video must be bought"));
        }
        let mut params = json!({"uri": uri});
        for k in ["signature", "signature_ts"] {
            if let Some(x) = query_param(url, k) {
                params[k] = json!(x);
            }
        }
        let got = call(http, "get", params).await?;
        let su = jstr(&got, &["streaming_url"]).ok_or_else(|| ExtractError::unavailable("LBRY gave no stream link"))?;
        let mut fs = Vec::new();
        // The v3 API serves the uploaded file itself.
        let direct = rx(r"/api/v\d+/").replace(&su, "/api/v3/").into_owned();
        let ext = jstr(v, &["source", "name"]).and_then(|n| n.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase())).filter(|e| e.len() <= 4).unwrap_or_else(|| "mp4".into());
        let mut orig = Format::http("original", &direct, &ext);
        orig.filesize = ju64(v, &["source", "size"]);
        orig.width = ju64(v, &["video", "width"]).map(|x| x as u32);
        orig.height = ju64(v, &["video", "height"]).map(|x| x as u32);
        orig.preference = Some(1);
        if st == "audio" {
            orig = orig.audio_only("unknown");
        }
        fs.push(orig);
        // A GET of the streaming link redirects to the HLS ladder when there is one.
        if st == "video" {
            if let Ok(p) = http.peek(&su, &referer).await {
                if p.url.contains(".m3u8") {
                    fs.push(Format::hls("hls", &p.url));
                }
            }
        }
        (jstr(&claim, &["claim_id"]).unwrap_or_default(), false, fs)
    } else if jstr(&claim, &["value_type"]).as_deref() == Some("stream") && st != "binary" {
        let chan = jstr(&claim, &["signing_channel", "claim_id"]).ok_or_else(|| ExtractError::unavailable("LBRY: livestream without a channel"))?;
        let d = http.get_json(&format!("https://api.odysee.live/livestream/is_live?channel_claim_id={chan}"), &[]).await?;
        if d["data"]["Live"].as_bool() != Some(true) {
            return Err(ExtractError::new("NOT_LIVE", "Odysee: this stream is not live"));
        }
        let u = jstr(&d, &["data", "VideoURL"]).ok_or_else(|| ExtractError::unavailable("Odysee gave no live stream link"))?;
        (chan, true, vec![Format::hls("hls", &u)])
    } else {
        return Err(ExtractError::unavailable(format!("LBRY: this claim is not a video or audio ({})", if st.is_empty() { "unknown" } else { &st })));
    };
    for f in &mut formats {
        f.http_headers.insert("Referer".into(), "https://odysee.com/".into());
    }
    let ch = &claim["signing_channel"];
    let name = jstr(&claim, &["name"]).unwrap_or_default();
    let title = jstr(v, &["title"]).unwrap_or(name.clone());
    let mut m = media("lbry", &id, &title, &permanent(&name, &jstr(&claim, &["claim_id"]).unwrap_or_default()));
    m.description = jstr(v, &["description"]);
    m.thumbnail = jstr(v, &["thumbnail", "url"]);
    m.timestamp = jnum(&claim, &["timestamp"]).map(|t| t as i64);
    m.upload_date = jnum(v, &["release_time"]).or(jnum(&claim, &["timestamp"])).map(|t| date_from_unix(t as i64));
    m.tags = v["tags"].as_array().map(|a| a.iter().filter_map(|t| t.as_str().map(str::to_string)).collect()).unwrap_or_default();
    m.duration = jnum(v, &[&st, "duration"]);
    m.channel = jstr(ch, &["value", "title"]);
    m.channel_id = jstr(ch, &["claim_id"]);
    m.uploader = m.channel.clone().or_else(|| jstr(ch, &["name"]));
    m.uploader_id = jstr(ch, &["name"]);
    m.is_live = Some(is_live);
    m.formats = formats;
    m.http_headers.insert("Referer".into(), "https://odysee.com/".into());
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(x: &str) -> Option<Kind> {
        Some(Kind::Stream(x.into()))
    }

    #[test]
    fn links() {
        assert_eq!(kind("https://lbry.tv/@LBRYFoundation:0"), Some(Kind::Channel("@LBRYFoundation#0".into())));
        assert_eq!(kind("https://lbry.tv/@LBRYFoundation"), Some(Kind::Channel("@LBRYFoundation".into())));
        assert_eq!(kind("lbry://@lbry#3f"), Some(Kind::Channel("@lbry#3f".into())));
        assert_eq!(kind("https://odysee.com/@BrodieRobertson:5?order=top"), Some(Kind::Channel("@BrodieRobertson#5".into())));
        assert_eq!(kind("https://odysee.com/$/playlist/ffef782f27486f0ac138bde8777f72ebdd0548c2"), Some(Kind::Playlist("ffef782f27486f0ac138bde8777f72ebdd0548c2".into())));
        assert_eq!(kind("https://odysee.com/$/list/9c6658b3dd21e4f2a0602d523a13150e2b48b770"), Some(Kind::Playlist("9c6658b3dd21e4f2a0602d523a13150e2b48b770".into())));
        assert_eq!(kind("https://odysee.com/$/playlist/938fb11d-215f-4d1c-ad64-723954df2184"), Some(Kind::Playlist("938fb11d-215f-4d1c-ad64-723954df2184".into())));
        assert_eq!(kind("https://lbry.tv/@Mantega:1/First-day-LBRY:1"), s("@Mantega#1/First-day-LBRY#1"));
        assert_eq!(kind("https://lbry.tv/Episode-1:e7"), s("Episode-1#e7"));
        assert_eq!(kind("https://lbry.tv/@LBRYFoundation/Episode-1"), s("@LBRYFoundation/Episode-1"));
        assert_eq!(kind("https://lbry.tv/$/download/Episode-1/e7d93d772bd87e2b62d5ab993c1c3ced86ebb396"), s("Episode-1#e7d93d772bd87e2b62d5ab993c1c3ced86ebb396"));
        assert_eq!(kind("https://odysee.com/$/embed/@lbry:3f/odysee:7"), s("@lbry#3f/odysee#7"));
        assert_eq!(kind("lbry://@lbry#3f/odysee#7"), s("@lbry#3f/odysee#7"));
        assert_eq!(
            kind("https://lbry.tv/@lacajadepandora:a/TRUMP-EST%C3%81-BIEN-PUESTO-con-Pilar-Baselga,-Carlos-Senra,-Luis-Palacios-(720p_30fps_H264-192kbit_AAC):1"),
            s("@lacajadepandora#a/TRUMP-ESTÁ-BIEN-PUESTO-con-Pilar-Baselga,-Carlos-Senra,-Luis-Palacios-(720p_30fps_H264-192kbit_AAC)#1")
        );
        assert_eq!(kind("https://odysee.com/$/discover"), None);
        assert_eq!(kind("https://odysee.com/"), None);
        assert_eq!(kind("https://example.com/@x"), None);
    }

    #[test]
    fn params() {
        let p = list_params("https://odysee.com/@x?order=top&duration=short&language=en", json!({"channel_ids": ["c"]}));
        assert_eq!(p["order_by"], json!(["effective_amount"]));
        assert_eq!(p["duration"], "<=240");
        assert_eq!(p["any_languages"], json!(["en", "none"]));
        assert_eq!(p["channel_ids"], json!(["c"]));
        assert_eq!(p["stream_types"], json!(["video", "audio"]));
    }
}
