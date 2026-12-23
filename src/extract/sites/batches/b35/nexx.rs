//! nexxOMNIA (nexx.cloud), the video platform many German sites use: API links (`api.nexx.cloud/v3[.x]/<domain>/
//! videos/byid/<id>`, `api.nexxcdn.com/...`, `arc.nexx.cloud/api/video/<id>.json`), `nexx:[<domain>:]<id>`, and
//! player embeds (`embed.nexx.cloud/<domain>/[video/]<hash>`). A video is read from the public arc API, or else
//! through a player session (`session/init`, then `videos/byid` with the request token the player derives from the
//! session's domain token). Its streams are built from the stream data for the three CDN types: Azure (HLS, DASH and
//! MP4s on the Akamai shield), 3Q (HLS, DASH, WebM and MP4s) and the "free" CDN (Akamai csmil HLS, or ce's MP4s, DASH
//! and HLS). [`embed_urls`] finds the JavaScript integration on a page.

use super::common::{hex, re, search};
use crate::extract::util::{jnum, jstr, parse_duration};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle};
use md5::{Digest, Md5};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

/// (domain id, video id) of an API link or `nexx:` id.
fn api_ids(url: &str) -> Option<(Option<String>, String)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(
        &RE,
        r"^(?:https?://api\.nexx(?:\.cloud|cdn\.com)/v3(?:\.\d)?/(?P<d>\d+)/videos/byid/|nexx:(?:(?P<ds>\d+):)?|https?://arc\.nexx\.cloud/api/video/)(?P<id>\d+)",
    )
    .captures(url)?;
    Some((c.name("d").or(c.name("ds")).map(|m| m.as_str().to_string()), c["id"].to_string()))
}

fn embed_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://embed\.nexx(?:\.cloud|cdn\.com)/\d+/(?:video/)?([^/?#&]+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    api_ids(url).is_some() || embed_id(url).is_some()
}

/// The nexx API links of the videos a page's JavaScript integration plays (`_play.init(..., <id>)`).
pub fn embed_urls(page: &str) -> Vec<String> {
    let Some(domain) = search(page, &[r#"<script\b[^>]+\bsrc=["'](?:https?:)?//(?:require|arc)\.nexx(?:\.cloud|cdn\.com)/(?:sdk/)?(\d+)"#]) else {
        return Vec::new();
    };
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r#"(?is)onPLAYReady.+?_play\.(?:init|(?:control\.)?addPlayer)\s*\(.+?\s*,\s*["']?(\d+)"#)
        .captures_iter(page)
        .map(|c| format!("https://api.nexx.cloud/v3/{domain}/videos/byid/{}", &c[1]))
        .collect()
}

fn s(v: &Value, k: &str) -> String {
    jstr(v, &[k]).unwrap_or_default()
}

fn int(v: &Value, k: &str) -> i64 {
    jnum(v, &[k]).map(|n| n as i64).unwrap_or(0)
}

fn shield(sd: &Value, kind: &str) -> Option<String> {
    ["", "S"].iter().find_map(|sec| jstr(sd, &[&format!("cdnShield{kind}HTTP{sec}")]).map(|h| format!("http{}://{h}", sec.to_lowercase())))
}

fn progressive(id: &str, u: &str, tbr: Option<f64>, wh: &str) -> Format {
    let mut f = Format::http(id, u, crate::extract::util::url_ext(u).as_deref().unwrap_or("mp4"));
    f.tbr = tbr;
    if let Some((w, h)) = wh.split_once('x') {
        f.width = w.parse().ok();
        f.height = h.parse().ok();
    }
    f
}

fn azure_formats(video: &Value, id: &str) -> Vec<Format> {
    let sd = &video["streamdata"];
    let account = s(sd, "azureAccount");
    let base_for = |kind: &str, statik: bool| {
        shield(sd, kind).unwrap_or_else(|| {
            let prefix = if account.contains("fb") {
                if statik { "df" } else { "f" }
            } else if statik {
                "d"
            } else {
                "p"
            };
            let n: u32 = account.replace("nexxplayplus", "").replace("nexxplayfb", "").parse().unwrap_or(0);
            format!("http://nx-{prefix}{n:02}.akamaized.net/")
        })
    };
    let locator = s(sd, "azureLocator");
    let ml = video["general"]["language_raw"].as_str().unwrap_or("").contains(',');
    let manifest = format!("{}{locator}/{id}_src{}.ism/Manifest", base_for("", false), if ml { "_manifest" } else { "" });
    let token = jstr(video, &["protectiondata", "token"]).map(|t| format!("?hdnts={t}")).unwrap_or_default();
    let mut out = vec![Format::hls("azure-hls", &format!("{manifest}(format=m3u8-aapl){token}")), Format::dash("azure-dash", &format!("{manifest}(format=mpd-time-csf){token}"))];
    let prog = base_for("Prog", true);
    for fd in s(sd, "azureFileDistribution").split(',') {
        let parts: Vec<&str> = fd.split(':').collect();
        if parts.len() != 2 {
            continue;
        }
        let Ok(tbr) = parts[0].parse::<f64>() else { continue };
        if tbr <= 0.0 {
            continue;
        }
        let tbr_s = parts[0].trim_start_matches('0');
        out.push(progressive(&format!("azure-http-{tbr_s}"), &format!("{prog}{locator}/{id}_src_{}_{tbr_s}.mp4", parts[1]), Some(tbr), parts[1]));
    }
    out
}

fn q3_formats(video: &Value) -> Vec<Format> {
    let sd = &video["streamdata"];
    let (acc, prefix, locator, hash) = (s(sd, "qAccount"), s(sd, "qPrefix"), s(sd, "qLocator"), s(sd, "qHash"));
    let protection = jstr(video, &["protectiondata", "key"]);
    let base_for = |kind: &str| {
        shield(sd, kind).unwrap_or_else(|| {
            let t = if kind.eq_ignore_ascii_case("prog") { "prog" } else { "streaming" };
            format!("http://sdn-global-{t}-cache.3qsdn.com/{}", protection.as_ref().map(|k| format!("s/{k}/")).unwrap_or_default())
        })
    };
    let stream = base_for("");
    let hls_hash = jstr(sd, &["qHEVCHash"]).unwrap_or_else(|| hash.clone());
    let mut out = vec![
        Format::hls("3q-hls", &format!("{stream}{acc}/files/{prefix}/{locator}/{acc}-{hls_hash}.ism/manifest.m3u8")),
        Format::dash("3q-dash", &format!("{stream}{acc}/files/{prefix}/{locator}/{acc}-{hash}.ism/manifest.mpd")),
    ];
    let prog = base_for("Prog");
    for fd in s(sd, "qReferences").split(',') {
        let p: Vec<&str> = fd.split(':').collect();
        if p.len() != 3 {
            continue;
        }
        let tbr = p[1].parse::<f64>().ok().map(|t| (t / 1000.0).round()).filter(|t| *t > 0.0);
        let id = match tbr {
            Some(t) => format!("3q-{}-{t}", p[0]),
            None => format!("3q-{}", p[0]),
        };
        let mut f = Format::http(&id, &format!("{prog}{acc}/uploads/{acc}-{}.webm", p[2]), "webm");
        f.tbr = tbr;
        out.push(f);
    }
    for fd in s(sd, "azureFileDistribution").split(',') {
        let p: Vec<&str> = fd.split(':').collect();
        if p.len() != 3 {
            continue;
        }
        let tbr = p[0].parse::<f64>().ok().map(|t| t.trunc()).filter(|t| *t > 0.0);
        let id = format!("3q-http-{}", tbr.map(|t| t.to_string()).unwrap_or_default());
        out.push(progressive(id.trim_end_matches('-'), &format!("{prog}{acc}/files/{prefix}/{locator}/{}.mp4", p[2]), tbr, p[1]));
    }
    out
}

fn free_formats(video: &Value, id: &str) -> Result<Vec<Format>> {
    let sd = &video["streamdata"];
    let hash = s(&video["general"], "hash");
    let mut ps = s(sd, "originalDomain");
    if int(sd, "applyFolderHierarchy") == 1 {
        let r: String = format!("{:04}", id.parse::<u64>().unwrap_or(0)).chars().rev().collect();
        ps.push_str(&format!("/{}/{}", &r[0..2], &r[2..4]));
    }
    ps.push_str(&format!("/{id}/{hash}_"));
    let t = format!("http://%s{ps}");
    let fd: Vec<String> = s(sd, "azureFileDistribution").split(',').map(str::to_string).collect();
    let p0 = |p: i64| if int(sd, "applyAzureStructure") == 1 { format!("_{p}") } else { String::new() };
    let mut out = Vec::new();
    let tmpl = match s(sd, "cdnProvider").as_str() {
        "ak" => {
            let mut t = format!("{t},");
            for i in &fd {
                let p: Vec<&str> = i.split(':').collect();
                if p.len() < 2 {
                    continue;
                }
                t.push_str(&format!("{}{},", p[1], p0(p[0].parse().unwrap_or(0))));
            }
            t + ".mp4.csmil/master.%s"
        }
        "ce" => {
            let mut k: Vec<&str> = t.split('/').collect();
            let h = k.pop().unwrap_or("").to_string();
            let joined = k.join("/");
            let http_base = joined.replacen("%s", &s(sd, "cdnPathHTTP"), 1);
            let mut t = format!("{joined}/asset.ism/manifest.%s?dcp_ver=aos4&videostream=");
            let mut last = String::new();
            for i in &fd {
                let p: Vec<&str> = i.split(':').collect();
                if p.len() < 2 {
                    continue;
                }
                let tbr: i64 = p[0].parse().unwrap_or(0);
                let filename = format!("{h}{}{}.mp4", p[1], p0(tbr));
                out.push(progressive(&format!("free-http-{tbr}"), &format!("{http_base}/{filename}"), Some(tbr as f64), p[1]));
                t.push_str(&format!("{filename}:{},", tbr * 1000));
                last = filename;
            }
            let t = t.trim_end_matches(',').to_string();
            let t = format!("{t}&audiostream={last}");
            out.push(Format::dash("free-dash", &t.replacen("%s", &s(sd, "cdnPathDASH"), 1).replacen("%s", "mpd", 1)));
            t
        }
        other => return Err(ExtractError::unavailable(format!("nexx: the free CDN {other:?} isn't supported"))),
    };
    out.push(Format::hls("free-hls", &tmpl.replacen("%s", &s(sd, "cdnPathHLS"), 1).replacen("%s", "m3u8", 1)));
    Ok(out)
}

/// The formats of a video's stream data.
fn formats(video: &Value, id: &str) -> Result<Vec<Format>> {
    match s(&video["streamdata"], "cdnType").as_str() {
        "azure" => Ok(azure_formats(video, id)),
        "3q" => Ok(q3_formats(video)),
        "free" => free_formats(video, id),
        other => Err(ExtractError::unavailable(format!("nexx: {other} streams are not supported"))),
    }
}

/// The video of an API answer's `result` (an object, or a list to pick `id` from).
fn find_video(result: &Value, id: &str) -> Option<Value> {
    match result {
        Value::Object(_) => Some(result.clone()),
        Value::Array(a) => a.iter().find(|v| jstr(v, &["general", "ID"]).as_deref() == Some(id)).cloned(),
        _ => None,
    }
}

/// The request token of a `videos/byid` call: md5 of the operation, the domain and the secret the player cuts out of
/// the session's domain token (by the device id's first and last digits).
fn request_token(op: &str, domain: &str, domaintoken: &str, device: &str) -> String {
    let first: usize = device[..1].parse().unwrap_or(0);
    let last: usize = device[device.len() - 1..].parse().unwrap_or(0);
    let secret = domaintoken.get(first..).unwrap_or("");
    let secret = &secret[..secret.len().saturating_sub(last)];
    hex(&Md5::digest(format!("{op}{domain}{secret}").as_bytes()))
}

async fn call(http: &Http, domain: &str, path: &str, form: &[(&str, &str)], headers: &[(&str, &str)]) -> Result<Value> {
    let mut hs = vec![("Content-Type", "application/x-www-form-urlencoded; charset=UTF-8")];
    hs.extend_from_slice(headers);
    let (_, body) = super::common::post_form_status(http, &format!("https://api.nexx.cloud/v3/{domain}/{path}"), form, &hs).await?;
    let v: Value = serde_json::from_str(&body).map_err(|_| ExtractError::parse("nexx: the API didn't answer JSON"))?;
    let status = jnum(&v, &["metadata", "status"]).unwrap_or(200.0) as u16;
    if !(200..300).contains(&status) {
        let hint = jstr(&v, &["metadata", "errorhint"]).unwrap_or_else(|| status.to_string());
        return Err(ExtractError::unavailable(format!("nexx said: {hint}")));
    }
    Ok(v["result"].clone())
}

async fn by_session(http: &Http, domain: &str, id: &str) -> Result<Option<Value>> {
    let now = super::common::now();
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0);
    let device = format!("{}:{now}:{}{}", 1 + nanos % 4, 10000 + nanos % 90000, 1 + (nanos / 7) % 9);
    let init = call(
        http,
        domain,
        "session/init",
        &[
            ("nxp_devh", device.as_str()),
            ("nxp_userh", ""),
            ("precid", "0"),
            ("playlicense", "0"),
            ("screenx", "1920"),
            ("screeny", "1080"),
            ("playerversion", "6.0.00"),
            ("gateway", "html5"),
            ("adGateway", ""),
            ("explicitlanguage", "en-US"),
            ("addTextTemplates", "1"),
            ("addDomainData", "1"),
            ("addAdModel", "1"),
        ],
        &[("X-Request-Enable-Auth-Fallback", "1")],
    )
    .await?;
    let cid = jstr(&init, &["general", "cid"]).ok_or_else(|| ExtractError::parse("nexx: no session id"))?;
    let dt = jstr(&init, &["device", "domaintoken"]).ok_or_else(|| ExtractError::parse("nexx: no domain token"))?;
    let token = request_token("byid", domain, &dt, &device);
    let r = call(
        http,
        domain,
        &format!("videos/byid/{id}"),
        &[
            ("additionalfields", "language,channel,format,licenseby,slug,fileversion,episode,season"),
            ("addInteractionOptions", "1"),
            ("addStatusDetails", "1"),
            ("addStreamDetails", "1"),
            ("addFeatures", "1"),
            ("addCaptions", "vtt"),
            ("addScenes", "1"),
            ("addChapters", "1"),
            ("addHotSpots", "1"),
            ("addConnectedMedia", "persons"),
            ("addBumpers", "1"),
        ],
        &[("X-Request-CID", &cid), ("X-Request-Token", &token)],
    )
    .await?;
    Ok(find_video(&r, id))
}

/// The video `id` (of `domain`, needed when the arc API doesn't know it).
pub async fn media(http: &Http, domain: Option<&str>, id: &str, url: &str) -> Result<Media> {
    let arc = http.get_json(&format!("https://arc.nexx.cloud/api/video/{id}.json"), &[]).await.ok();
    let mut video = arc.as_ref().and_then(|a| find_video(&a["result"], id));
    if video.is_none() {
        let d = domain.ok_or_else(|| ExtractError::unavailable("nexx: this video needs its domain id (nexx:<domain>:<id>)"))?;
        video = by_session(http, d, id).await?;
    }
    let video = video.ok_or_else(|| ExtractError::unavailable("nexx: no such video"))?;
    let g = &video["general"];
    let mut formats = formats(&video, id)?;
    // 3Q's `uploads/` WebM (the uploaded original) is often not served (404); keep it only when it is.
    let mut keep = Vec::with_capacity(formats.len());
    for f in &formats {
        keep.push(!f.url.contains("/uploads/") || http.client().head(&f.url).header("User-Agent", &http.user_agent).send().await.is_ok_and(|r| r.status().is_success()));
    }
    let mut k = keep.into_iter();
    formats.retain(|_| k.next().unwrap_or(true));
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for c in video["captiondata"].as_array().into_iter().flatten() {
        let Some(u) = jstr(c, &["url"]).filter(|_| c["data"].as_array().is_none_or(|d| d.is_empty())) else { continue };
        let lang = jstr(c, &["language"]).unwrap_or_else(|| "en".into());
        let ext = jstr(c, &["format"]).unwrap_or_else(|| "vtt".into());
        subtitles.entry(lang).or_default().push(Subtitle { url: u, ext, name: jstr(c, &["language_long"]).or_else(|| jstr(c, &["title"])) });
    }
    let ts = jnum(g, &["uploaded"]).map(|t| t as i64);
    Ok(Media {
        id: id.into(),
        title: jstr(g, &["title"]).unwrap_or_else(|| id.into()),
        extractor: "Nexx".into(),
        webpage_url: url.into(),
        description: jstr(g, &["description"]),
        uploader: jstr(g, &["studio"]).or_else(|| jstr(g, &["studio_adref"])),
        duration: jstr(g, &["runtime"]).and_then(|r| parse_duration(&r)),
        timestamp: ts,
        upload_date: ts.map(crate::extract::util::date_from_unix),
        thumbnail: jstr(&video, &["imagedata", "thumb"]),
        formats,
        subtitles,
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some((domain, id)) = api_ids(url) {
        return media(http, domain.as_deref(), &id, url).await.map(Extracted::Video);
    }
    embed_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http.get_text(url, &[]).await?;
    let link = embed_urls(&page).into_iter().next().ok_or_else(|| ExtractError::unavailable("nexx: no video in this embed"))?;
    Ok(Extracted::Url { url: link })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links() {
        assert_eq!(api_ids("https://api.nexx.cloud/v3/748/videos/byid/128907"), Some((Some("748".into()), "128907".into())));
        assert_eq!(api_ids("https://api.nexx.cloud/v3.1/741/videos/byid/1701834"), Some((Some("741".into()), "1701834".into())));
        assert_eq!(api_ids("nexx:741:1269984"), Some((Some("741".into()), "1269984".into())));
        assert_eq!(api_ids("nexx:128907"), Some((None, "128907".into())));
        assert_eq!(api_ids("https://arc.nexx.cloud/api/video/128907.json"), Some((None, "128907".into())));
        assert_eq!(embed_id("http://embed.nexx.cloud/748/KC1614647Z27Y7T?autoplay=1").as_deref(), Some("KC1614647Z27Y7T"));
        assert_eq!(embed_id("https://embed.nexx.cloud/11888/video/DSRTO7UVOX06S7").as_deref(), Some("DSRTO7UVOX06S7"));
        let page = r#"<script src="//arc.nexx.cloud/sdk/748.play"></script><script>window.onPLAYReady=function(){_play.init("player", 128907);}</script>"#;
        assert_eq!(embed_urls(page), vec!["https://api.nexx.cloud/v3/748/videos/byid/128907".to_string()]);
    }

    #[test]
    fn streams() {
        let azure = json!({"general": {"hash": "H"}, "streamdata": {"cdnType": "azure", "azureLocator": "LOC", "azureAccount": "nexxplayplus8",
            "azureFileDistribution": "0400:320x180,2500:1280x720", "cdnShieldHTTPS": "vcdn.example/", "cdnShieldProgHTTPS": "vcdn.example/"}, "protectiondata": {}});
        let f = formats(&azure, "128907").unwrap();
        assert_eq!(f[0].url, "https://vcdn.example/LOC/128907_src.ism/Manifest(format=m3u8-aapl)");
        assert_eq!(f[2].url, "https://vcdn.example/LOC/128907_src_320x180_400.mp4");
        assert_eq!((f[3].height, f[3].tbr), (Some(720), Some(2500.0)));
        let no_shield = json!({"streamdata": {"cdnType": "azure", "azureLocator": "L", "azureAccount": "nexxplayplus8"}});
        assert_eq!(formats(&no_shield, "1").unwrap()[0].url, "http://nx-p08.akamaized.net/L/1_src.ism/Manifest(format=m3u8-aapl)");
        let q3 = json!({"streamdata": {"cdnType": "3q", "qAccount": "22679", "qPrefix": "25/10/16", "qLocator": "12039045", "qHash": "7d7f",
            "cdnShieldHTTPS": "funk-02.akamaized.net/", "cdnShieldProgHTTPS": "funk-02dd.akamaized.net/",
            "qReferences": ",html5:2599308:Z4BQ", "azureFileDistribution": "1621.745:1024x576:32-J7M6"}});
        let f = formats(&q3, "1701834").unwrap();
        assert_eq!(f[0].url, "https://funk-02.akamaized.net/22679/files/25/10/16/12039045/22679-7d7f.ism/manifest.m3u8");
        assert_eq!(f[2].url, "https://funk-02dd.akamaized.net/22679/uploads/22679-Z4BQ.webm");
        assert_eq!((f[3].url.as_str(), f[3].width), ("https://funk-02dd.akamaized.net/22679/files/25/10/16/12039045/32-J7M6.mp4", Some(1024)));
        let free = json!({"general": {"hash": "HH"}, "streamdata": {"cdnType": "free", "cdnProvider": "ak", "originalDomain": 747, "applyFolderHierarchy": 1,
            "applyAzureStructure": 1, "azureFileDistribution": "400:320x180", "cdnPathHLS": "hls.example"}});
        let f = formats(&free, "1533779").unwrap();
        assert_eq!(f[0].url, "http://hls.example747/97/73/1533779/HH_,320x180_400,.mp4.csmil/master.m3u8");
        assert_eq!(request_token("byid", "741", "abcdefghijklmnop", "2:1:123453"), hex(&Md5::digest(b"byid741cdefghijklm")));
    }
}
