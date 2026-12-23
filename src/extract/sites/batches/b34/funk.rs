//! funk (`funk.net/{channel,playlist}/<x>/<slug>-<id>`): a nexx video of funk's nexx domain (741). The video comes
//! from nexx's public `arc` API (else a nexx player session, signed as the nexx web player does); its 3Q, Azure or
//! "free" CDN layout gives HLS, DASH and progressive MP4/WebM links.

use super::common::{media, rx};
use crate::extract::util::{jstr, ju64, parse_duration};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle};
use md5::{Digest, Md5};
use serde_json::Value;

const DOMAIN: &str = "741";

fn ids(url: &str) -> Option<(String, String)> {
    let c = rx(r"^https?://(?:(?:www|origin|play)\.)?funk\.net/(?:channel|playlist)/[^/?#]+/([0-9a-z-]+)-(\d+)").captures(url)?;
    Some((c[1].to_string(), c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    ids(url).is_some()
}

/// The video object for `id` in an API `result` (an object, or a list to search by `general.ID`).
fn find_video(result: &Value, id: &str) -> Option<Value> {
    match result {
        Value::Object(_) => Some(result.clone()),
        Value::Array(a) => a.iter().find(|v| jstr(v, &["general", "ID"]).as_deref() == Some(id)).cloned(),
        _ => None,
    }
}

/// `http[s]://<shield>` for a CDN shield type (`""` or `"Prog"`), as nexx's player picks it.
fn shield_base(sd: &Value, kind: &str, fallback: String) -> String {
    for secure in ["S", ""] {
        if let Some(s) = jstr(sd, &[&format!("cdnShield{kind}HTTP{secure}")]) {
            return format!("http{}://{}", if secure.is_empty() { "" } else { "s" }, s);
        }
    }
    fallback
}

fn width_height(s: &str) -> (Option<u32>, Option<u32>) {
    match s.split_once('x') {
        Some((w, h)) => (w.parse().ok(), h.parse().ok()),
        None => (None, None),
    }
}

fn formats_3q(v: &Value) -> Vec<Format> {
    let sd = &v["streamdata"];
    let (acc, prefix, locator, hash) = (jstr(sd, &["qAccount"]).unwrap_or_default(), jstr(sd, &["qPrefix"]).unwrap_or_default(), jstr(sd, &["qLocator"]).unwrap_or_default(), jstr(sd, &["qHash"]).unwrap_or_default());
    let key = jstr(v, &["protectiondata", "key"]);
    let key_part = key.map(|k| format!("s/{k}/")).unwrap_or_default();
    let base = shield_base(sd, "", format!("http://sdn-global-streaming-cache.3qsdn.com/{key_part}"));
    let prog = shield_base(sd, "Prog", format!("http://sdn-global-prog-cache.3qsdn.com/{key_part}"));
    let hevc = jstr(sd, &["qHEVCHash"]).unwrap_or_else(|| hash.clone());
    let mut out = vec![
        Format::hls("3q-hls", &format!("{base}{acc}/files/{prefix}/{locator}/{acc}-{hevc}.ism/manifest.m3u8")),
        Format::dash("3q-dash", &format!("{base}{acc}/files/{prefix}/{locator}/{acc}-{hash}.ism/manifest.mpd")),
    ];
    for r in jstr(sd, &["qReferences"]).unwrap_or_default().split(',') {
        let ss: Vec<&str> = r.split(':').collect();
        if ss.len() != 3 {
            continue;
        }
        let tbr = ss[1].parse::<f64>().ok().map(|t| t / 1000.0).filter(|t| *t > 0.0);
        let mut f = Format::http(&format!("3q-{}{}", ss[0], tbr.map(|t| format!("-{}", t as u64)).unwrap_or_default()), &format!("{prog}{acc}/uploads/{acc}-{}.webm", ss[2]), "webm");
        f.tbr = tbr;
        out.push(f);
    }
    for r in jstr(sd, &["azureFileDistribution"]).unwrap_or_default().split(',') {
        let ss: Vec<&str> = r.split(':').collect();
        if ss.len() != 3 {
            continue;
        }
        let tbr = ss[0].parse::<f64>().ok();
        let (w, h) = width_height(ss[1]);
        let mut f = Format::http(&format!("3q-http-{}", tbr.map(|t| t as u64).unwrap_or(0)), &format!("{prog}{acc}/files/{prefix}/{locator}/{}.mp4", ss[2]), "mp4");
        f.tbr = tbr;
        f.width = w;
        f.height = h;
        out.push(f);
    }
    out
}

fn formats_azure(v: &Value, id: &str) -> Vec<Format> {
    let sd = &v["streamdata"];
    let locator = jstr(sd, &["azureLocator"]).unwrap_or_default();
    let account = jstr(sd, &["azureAccount"]).unwrap_or_default();
    let fb = account.contains("fb");
    let num: u32 = account.replace("nexxplayplus", "").replace("nexxplayfb", "").parse().unwrap_or(0);
    let base = shield_base(sd, "", format!("http://nx-{}{num:02}.akamaized.net/", if fb { "f" } else { "p" }));
    let prog = shield_base(sd, "Prog", format!("http://nx-{}{num:02}.akamaized.net/", if fb { "df" } else { "d" }));
    let ml = jstr(v, &["general", "language_raw"]).unwrap_or_default().contains(',');
    let manifest = format!("{base}{locator}/{id}_src{}.ism/Manifest", if ml { "_manifest" } else { "" });
    let token = jstr(v, &["protectiondata", "token"]).map(|t| format!("?hdnts={t}")).unwrap_or_default();
    let mut out = vec![
        Format::hls("azure-hls", &format!("{manifest}(format=m3u8-aapl){token}")),
        Format::dash("azure-dash", &format!("{manifest}(format=mpd-time-csf){token}")),
    ];
    for r in jstr(sd, &["azureFileDistribution"]).unwrap_or_default().split(',') {
        let ss: Vec<&str> = r.split(':').collect();
        let Some(tbr) = (ss.len() == 2).then(|| ss[0].parse::<u64>().ok()).flatten().filter(|t| *t > 0) else { continue };
        let (w, h) = width_height(ss[1]);
        let mut f = Format::http(&format!("azure-http-{tbr}"), &format!("{prog}{locator}/{id}_src_{}_{tbr}.mp4", ss[1]), "mp4");
        f.tbr = Some(tbr as f64);
        f.width = w;
        f.height = h;
        out.push(f);
    }
    out
}

fn formats_free(v: &Value, id: &str) -> Vec<Format> {
    let sd = &v["streamdata"];
    let hash = jstr(v, &["general", "hash"]).unwrap_or_default();
    let mut ps = jstr(sd, &["originalDomain"]).unwrap_or_default();
    if ju64(sd, &["applyFolderHierarchy"]) == Some(1) {
        let s: String = format!("{:04}", id.parse::<u64>().unwrap_or(0)).chars().rev().collect();
        ps.push_str(&format!("/{}/{}", &s[0..2], &s[2..4]));
    }
    ps.push_str(&format!("/{id}/{hash}_"));
    let azure = ju64(sd, &["applyAzureStructure"]) == Some(1);
    let p0 = |p: &str| if azure { format!("_{p}") } else { String::new() };
    let fd: Vec<String> = jstr(sd, &["azureFileDistribution"]).unwrap_or_default().split(',').map(str::to_string).collect();
    let provider = jstr(sd, &["cdnProvider"]).unwrap_or_default();
    let mut out = Vec::new();
    if provider == "ak" {
        let mut t = format!("http://{}{ps},", jstr(sd, &["cdnPathHLS"]).unwrap_or_default());
        for i in &fd {
            if let Some((tbr, name)) = i.split_once(':') {
                t.push_str(&format!("{name}{},", p0(tbr)));
            }
        }
        out.push(Format::hls("free-hls", &format!("{t}.mp4.csmil/master.m3u8")));
    } else if provider == "ce" {
        let http_base = format!("http://{}{}", jstr(sd, &["cdnPathHTTP"]).unwrap_or_default(), ps.rsplit_once('/').map(|x| x.0).unwrap_or(&ps));
        let h = ps.rsplit('/').next().unwrap_or("");
        for i in &fd {
            let Some((tbr, name)) = i.split_once(':') else { continue };
            let mut f = Format::http(&format!("free-http-{tbr}"), &format!("{http_base}/{h}{name}{}.mp4", p0(tbr)), "mp4");
            f.tbr = tbr.parse().ok();
            let (w, hh) = width_height(name);
            f.width = w;
            f.height = hh;
            out.push(f);
        }
    }
    out
}

/// The video object: from nexx's `arc` API, else through a player session.
async fn video(http: &Http, id: &str) -> Result<Value> {
    if let Ok(r) = http.get_json(&format!("https://arc.nexx.cloud/api/video/{id}.json"), &[]).await {
        if let Some(v) = find_video(&r["result"], id) {
            return Ok(v);
        }
    }
    let api = format!("https://api.nexx.cloud/v3/{DOMAIN}");
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let r1 = (now % 4) + 1;
    let r9 = (now % 9) + 1;
    let device = format!("{r1}:{now}:{}{r9}", 10000 + (now * 7919) % 90000);
    let ct = [("Content-Type", "application/x-www-form-urlencoded; charset=UTF-8")];
    let init = http
        .post_form(
            &format!("{api}/session/init"),
            &[
                ("nxp_devh", device.as_str()), ("nxp_userh", ""), ("precid", "0"), ("playlicense", "0"), ("screenx", "1920"), ("screeny", "1080"),
                ("playerversion", "6.0.00"), ("gateway", "html5"), ("adGateway", ""), ("explicitlanguage", "en-US"), ("addTextTemplates", "1"),
                ("addDomainData", "1"), ("addAdModel", "1"),
            ],
            &[ct[0], ("X-Request-Enable-Auth-Fallback", "1")],
        )
        .await?;
    let init: Value = serde_json::from_str(&init).map_err(|e| ExtractError::parse(format!("nexx: session answer not JSON ({e})")))?;
    let cid = jstr(&init, &["result", "general", "cid"]).ok_or_else(|| ExtractError::parse("nexx: no session id"))?;
    let token = jstr(&init, &["result", "device", "domaintoken"]).unwrap_or_default();
    let secret = token.get(r1 as usize..token.len().saturating_sub(r9 as usize)).unwrap_or("");
    let sig = format!("{:x}", Md5::digest(format!("byid{DOMAIN}{secret}").as_bytes()));
    let body = http
        .post_form(
            &format!("{api}/videos/byid/{id}"),
            &[("additionalfields", "language,channel,format,licenseby,slug,fileversion,episode,season"), ("addStreamDetails", "1"), ("addCaptions", "vtt"), ("addStatusDetails", "1")],
            &[ct[0], ("X-Request-CID", &cid), ("X-Request-Token", &sig)],
        )
        .await?;
    let r: Value = serde_json::from_str(&body).map_err(|e| ExtractError::parse(format!("nexx: answer not JSON ({e})")))?;
    if let Some(hint) = jstr(&r, &["metadata", "errorhint"]) {
        if ju64(&r, &["metadata", "status"]).is_some_and(|s| !(200..300).contains(&s)) {
            return Err(ExtractError::unavailable(format!("nexx said: {hint}")));
        }
    }
    find_video(&r["result"], id).ok_or_else(|| ExtractError::unavailable("nexx: no such video"))
}

fn media_of(v: &Value, id: &str, url: &str) -> Result<Media> {
    let g = &v["general"];
    let cdn = jstr(v, &["streamdata", "cdnType"]).unwrap_or_default();
    let formats = match cdn.as_str() {
        "3q" => formats_3q(v),
        "azure" => formats_azure(v, id),
        "free" => formats_free(v, id),
        other => return Err(ExtractError::unavailable(format!("nexx: {other} formats are not supported"))),
    };
    if v["protectiondata"]["drm"].is_object() && formats.is_empty() {
        return Err(ExtractError::drm("funk"));
    }
    let title = jstr(g, &["title"]).unwrap_or_else(|| id.to_string());
    let mut m = media("Funk", id, &title, url);
    m.formats = formats;
    m.description = jstr(g, &["description"]).or_else(|| jstr(g, &["teaser"]));
    m.timestamp = g["uploaded"].as_i64();
    m.upload_date = m.timestamp.map(crate::extract::util::date_from_unix);
    m.duration = jstr(g, &["runtime"]).and_then(|r| parse_duration(&r));
    m.thumbnail = jstr(v, &["imagedata", "thumb"]);
    m.uploader = jstr(g, &["studio"]).or_else(|| jstr(g, &["studio_adref"]));
    for s in v["captiondata"].as_array().into_iter().flatten() {
        if let Some(u) = jstr(s, &["url"]) {
            let lang = jstr(s, &["language"]).unwrap_or_else(|| "en".into());
            m.subtitles.entry(lang).or_default().push(Subtitle { url: u, ext: jstr(s, &["format"]).unwrap_or_else(|| "vtt".into()), name: jstr(s, &["language_long"]).or_else(|| jstr(s, &["title"])) });
        }
    }
    Ok(m)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (_slug, id) = ids(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let v = video(http, &id).await?;
    Ok(Extracted::Video(media_of(&v, &id, url)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls_and_3q() {
        assert_eq!(ids("https://www.funk.net/channel/ba-793/die-lustigsten-instrumente-aus-dem-internet-teil-2-1155821"), Some(("die-lustigsten-instrumente-aus-dem-internet-teil-2".into(), "1155821".into())));
        assert_eq!(ids("https://play.funk.net/playlist/neuesteVideos/george-floyd-2004391").map(|x| x.1).as_deref(), Some("2004391"));
        assert!(ids("https://www.funk.net/channel/ba-793").is_none());
        let v = json!({"general": {"ID": 1155821, "title": "T", "runtime": "00:07:06", "uploaded": 1514507395},
            "streamdata": {"cdnType": "3q", "qAccount": "22679", "qPrefix": "21/01/29", "qLocator": "2678314", "qHash": "xmw",
                "cdnShieldHTTPS": "funk-02.akamaized.net/", "cdnShieldProgHTTPS": "funk-02dd.akamaized.net/",
                "azureFileDistribution": "0462:426x240:5-fjH,3018:1280x720:2-Hkg", "qReferences": ",html5:2662590:jJH"}});
        let m = media_of(&v, "1155821", "https://www.funk.net/x").unwrap();
        assert_eq!(m.formats[0].url, "https://funk-02.akamaized.net/22679/files/21/01/29/2678314/22679-xmw.ism/manifest.m3u8");
        assert_eq!(m.formats.len(), 5);
        assert_eq!(m.formats[2].url, "https://funk-02dd.akamaized.net/22679/uploads/22679-jJH.webm");
        assert_eq!(m.formats[4].height, Some(720));
        assert_eq!(m.duration, Some(426.0));
        assert_eq!(find_video(&json!([{"general": {"ID": 5}}, {"general": {"ID": 7}}]), "7").unwrap()["general"]["ID"], 7);
    }
}
