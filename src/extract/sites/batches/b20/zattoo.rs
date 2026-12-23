//! Zattoo and the white-label IPTV services built on it (NetPlus, M-net, Waly, BBV, VTX, Glattvision, SAK, EWE,
//! Quantum, Osnatel, 1&1, Salt): programmes (replay), live channels, recordings and Zattoo's on-demand movies, through
//! the `zapi` web API. Every service needs an account: pass `--cookies` from a signed-in browser (without them, or with
//! a signed-out session, the answer is LOGIN_REQUIRED). Streams that only come with a DRM licence answer DRM_PROTECTED.

use crate::extract::util::{jnum, jstr, query_param};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use regex::Regex;
use serde_json::Value;

/// (service name, web host, API host).
const SERVICES: [(&str, &str, &str); 13] = [
    ("Zattoo", "zattoo.com", "zattoo.com"),
    ("NetPlusTV", "netplus.tv", "www.netplus.tv"),
    ("MNetTV", "tvplus.m-net.de", "tvplus.m-net.de"),
    ("WalyTV", "player.waly.tv", "player.waly.tv"),
    ("BBVTV", "bbv-tv.net", "www.bbv-tv.net"),
    ("VTXTV", "vtxtv.ch", "www.vtxtv.ch"),
    ("GlattvisionTV", "iptv.glattvision.ch", "iptv.glattvision.ch"),
    ("SAKTV", "saktv.ch", "www.saktv.ch"),
    ("EWETV", "tvonline.ewe.de", "tvonline.ewe.de"),
    ("QuantumTV", "quantum-tv.com", "www.quantum-tv.com"),
    ("OsnatelTV", "tvonline.osnatel.de", "tvonline.osnatel.de"),
    ("EinsUndEinsTV", "1und1.tv", "www.1und1.tv"),
    ("SaltTV", "tv.salt.ch", "tv.salt.ch"),
];

#[derive(Debug, Clone, PartialEq)]
enum Kind {
    /// A programme (replay), by programme id.
    Video(String),
    /// A recording, by recording id.
    Recording(String),
    /// An on-demand movie (Zattoo only).
    Movie(String),
    /// A live channel, by name.
    Live(String),
}

struct Service {
    name: &'static str,
    api: &'static str,
}

/// `https?://(www.)?<host>/` and the rest of the link, for a known service.
fn service(url: &str) -> Option<(Service, String)> {
    let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"))?;
    let rest = rest.strip_prefix("www.").unwrap_or(rest);
    SERVICES.iter().find_map(|(name, host, api)| {
        let path = rest.strip_prefix(host)?.strip_prefix('/')?;
        Some((Service { name, api }, path.to_string()))
    })
}

/// yt-dlp's `_create_valid_url`: `<anything>?...<qs>=<id>`, or `<base>/<id>`.
fn find(path: &str, id: &str, qs: &str, base: Option<&str>) -> Option<String> {
    let pat = match base {
        Some(b) => format!(r"^(?:[^?#]+\?(?:[^#]+&)?{qs}=({id})|{b}/({id}))"),
        None => format!(r"^[^?#]+\?(?:[^#]+&)?{qs}=({id})"),
    };
    let c = Regex::new(&pat).ok()?.captures(path)?;
    c.get(1).or(c.get(2)).map(|m| m.as_str().to_string())
}

fn kind(url: &str) -> Option<(Service, Kind)> {
    let (svc, path) = service(url)?;
    let k = if let Some(id) = find(&path, r"\d+", "program", Some("(?:program|watch)/[^/]+")) {
        Kind::Video(id)
    } else if let Some(id) = find(&path, r"\d+", "recording", None) {
        Kind::Recording(id)
    } else if let Some(id) = find(&path, r"\w+", "movie_id", Some("vod/movies")).filter(|_| svc.name == "Zattoo") {
        Kind::Movie(id)
    } else if let Some(id) = find(&path, r"[^/?&#]+", "channel", Some("live")) {
        Kind::Live(id)
    } else {
        return None;
    };
    Some((svc, k))
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// Formats of one `watch` answer: its `stream.watch_urls`; the second value tells whether some were DRM-only.
fn watch_formats(d: &Value, stream_type: &str) -> (Vec<Format>, bool) {
    let mut out = Vec::new();
    let mut drm = false;
    for w in d["stream"]["watch_urls"].as_array().into_iter().flatten() {
        let Some(u) = jstr(w, &["url"]).filter(|u| u.starts_with("http")) else { continue };
        if jstr(w, &["license_url"]).is_some() {
            drm = true;
            continue;
        }
        let audio = jstr(w, &["audio_channel"]);
        let id = [Some(stream_type.to_string()), jstr(w, &["maxrate"]).filter(|m| m != "0"), audio.clone()]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join("-");
        let mut f = if stream_type.starts_with("dash") { Format::dash(&id, &u) } else { Format::hls(&id, &u) };
        if audio.as_deref() == Some("A") {
            f.preference = Some(1);
        }
        out.push(f);
    }
    if d["stream"]["drm_required"].as_bool() == Some(true) || jstr(d, &["stream", "license_url"]).is_some() {
        drm = true;
    }
    (out, drm)
}

/// Asks `watch_url` for the DASH and HLS streams.
async fn formats(http: &Http, svc: &Service, watch_url: &str, extra: &[(&str, &str)]) -> Result<Vec<Format>> {
    let (mut out, mut drm, mut last) = (Vec::new(), false, None);
    for st in ["dash", "hls7"] {
        let mut form = vec![("https_watch_urls", "True"), ("stream_type", st)];
        form.extend_from_slice(extra);
        match http.post_form(watch_url, &form, &[("Accept", "application/json")]).await {
            Ok(body) => {
                let d: Value = serde_json::from_str(&body).unwrap_or_default();
                let (f, d) = watch_formats(&d, st);
                out.extend(f);
                drm |= d;
            }
            Err(e) => last = Some(e),
        }
    }
    if out.is_empty() {
        if drm {
            return Err(ExtractError::drm(svc.name));
        }
        return Err(match last {
            Some(e) if e.code == "HTTP_FORBIDDEN" => ExtractError::unavailable(format!("{}: this stream isn't available to your account or country", svc.name)),
            Some(e) => e,
            None => ExtractError::unavailable(format!("{}: no stream for this video", svc.name)),
        });
    }
    Ok(out)
}

/// A programme's channel id and metadata.
async fn program(http: &Http, host: &str, hash: &str, id: &str, svc: &Service) -> Result<(String, Media)> {
    let d = http.get_json(&format!("{host}/zapi/v2/cached/program/power_details/{hash}?program_ids={id}&complete=True"), &[]).await?;
    let p = d["programs"].get(0).ok_or_else(|| ExtractError::unavailable(format!("{}: programme not found", svc.name)))?;
    let cid = jstr(p, &["cid"]).ok_or_else(|| ExtractError::parse(format!("{}: no channel for this programme", svc.name)))?;
    let strings = |k: &str| p[k].as_array().into_iter().flatten().filter_map(|x| x.as_str().map(str::to_string)).collect::<Vec<_>>();
    let m = Media {
        id: id.to_string(),
        title: jstr(p, &["t"]).or_else(|| jstr(p, &["et"])).unwrap_or_else(|| id.to_string()),
        extractor: svc.name.into(),
        description: jstr(p, &["d"]),
        thumbnail: jstr(p, &["i_url"]),
        uploader: jstr(p, &["channel_name"]),
        channel: jstr(p, &["channel_name"]),
        tags: strings("g").into_iter().chain(strings("c")).collect(),
        ..Default::default()
    };
    Ok((cid, m))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (svc, k) = kind(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let host = format!("https://{}", svc.api);
    let login = || ExtractError::login(format!("{}: an account is needed; pass --cookies from a browser signed in to {}", svc.name, svc.api));
    if !http.has_cookies_for(&host) {
        return Err(login());
    }
    let session = http.get_json(&format!("{host}/zapi/v3/session"), &[("Accept", "application/json")]).await?;
    let session = if session["session"].is_object() { &session["session"] } else { &session };
    if session["account"].is_null() && session["active"].as_bool() != Some(true) {
        return Err(login());
    }
    let hash = jstr(session, &["power_guide_hash"]).ok_or_else(login)?;
    let mut m = match &k {
        Kind::Video(id) => {
            let (cid, mut m) = program(http, &host, &hash, id, &svc).await?;
            m.formats = formats(http, &svc, &format!("{host}/zapi/v3/watch/replay/{cid}/{id}"), &[]).await?;
            m
        }
        Kind::Recording(rec) => {
            let list = http.get_json(&format!("{host}/zapi/v2/playlist"), &[]).await?;
            let pid = list["recordings"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|r| jstr(r, &["id"]).as_deref() == Some(rec.as_str()))
                .and_then(|r| jstr(r, &["program_id"]))
                .ok_or_else(|| ExtractError::unavailable(format!("{}: recording {rec} isn't in your recordings", svc.name)))?;
            let (_, mut m) = program(http, &host, &hash, &pid, &svc).await?;
            m.formats = formats(http, &svc, &format!("{host}/zapi/watch/recording/{rec}"), &[]).await?;
            m
        }
        Kind::Movie(id) => {
            let d = http.get_json(&format!("{host}/zapi/vod/movies/{id}"), &[]).await?;
            let token = jstr(&d, &["terms_catalog", "0", "terms", "0", "token"]).or_else(|| query_param(url, "term_token"));
            let token = token.ok_or_else(|| ExtractError::unavailable(format!("{}: this movie isn't available to your account", svc.name)))?;
            let ty = jstr(&d, &["type"]).unwrap_or_else(|| "Film".into());
            let extra = [("teasable_id", id.as_str()), ("term_token", token.as_str()), ("teasable_type", ty.as_str())];
            Media {
                id: id.clone(),
                title: jstr(&d, &["title"]).unwrap_or_else(|| id.clone()),
                extractor: svc.name.into(),
                description: jstr(&d, &["description"]),
                duration: jnum(&d, &["duration"]),
                tags: d["categories"].as_array().into_iter().flatten().filter_map(|x| x.as_str().map(str::to_string)).collect(),
                formats: formats(http, &svc, &format!("{host}/zapi/watch/vod/video"), &extra).await?,
                ..Default::default()
            }
        }
        Kind::Live(name) => {
            let d = http.get_json(&format!("{host}/zapi/v2/cached/channels/{hash}?details=False"), &[]).await?;
            let cid = d["channel_groups"]
                .as_array()
                .into_iter()
                .flatten()
                .flat_map(|g| g["channels"].as_array().into_iter().flatten())
                .find(|c| jstr(c, &["cid"]).is_some() && (jstr(c, &["display_alias"]).as_deref() == Some(name) || jstr(c, &["cid"]).as_deref() == Some(name)))
                .and_then(|c| jstr(c, &["cid"]))
                .ok_or_else(|| ExtractError::unavailable(format!("{}: no channel {name} in your line-up", svc.name)))?;
            Media {
                id: name.clone(),
                title: name.clone(),
                extractor: svc.name.into(),
                is_live: Some(true),
                formats: formats(http, &svc, &format!("{host}/zapi/watch/live/{cid}"), &[("timeshift", "10800")]).await?,
                ..Default::default()
            }
        }
    };
    m.webpage_url = url.to_string();
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn k(url: &str) -> Option<(&'static str, Kind)> {
        kind(url).map(|(s, k)| (s.name, k))
    }

    #[test]
    fn links() {
        assert_eq!(k("https://zattoo.com/program/zdf/250170418"), Some(("Zattoo", Kind::Video("250170418".into()))));
        assert_eq!(k("https://zattoo.com/guide/german?channel=srf1&program=169860555"), Some(("Zattoo", Kind::Video("169860555".into()))));
        assert_eq!(k("https://zattoo.com/channels/german?channel=srf_zwei"), Some(("Zattoo", Kind::Live("srf_zwei".into()))));
        assert_eq!(k("https://zattoo.com/live/srf1"), Some(("Zattoo", Kind::Live("srf1".into()))));
        assert_eq!(k("https://zattoo.com/vod/movies/7521"), Some(("Zattoo", Kind::Movie("7521".into()))));
        assert_eq!(k("https://zattoo.com/ondemand?movie_id=7521&term_token=9f00f43183269484edde"), Some(("Zattoo", Kind::Movie("7521".into()))));
        assert_eq!(k("https://zattoo.com/recordings?recording=193615508"), Some(("Zattoo", Kind::Recording("193615508".into()))));
        assert_eq!(k("https://zattoo.com/tc/ptc_recordings_all_recordings?recording=193615420"), Some(("Zattoo", Kind::Recording("193615420".into()))));
        assert_eq!(k("https://netplus.tv/program/daserste/210177916"), Some(("NetPlusTV", Kind::Video("210177916".into()))));
        assert_eq!(k("https://www.netplus.tv/watch/abc/210177916"), Some(("NetPlusTV", Kind::Video("210177916".into()))));
        assert_eq!(k("https://tvplus.m-net.de/live/daserste"), Some(("MNetTV", Kind::Live("daserste".into()))));
        assert_eq!(k("https://player.waly.tv/recordings?recording=193615508"), Some(("WalyTV", Kind::Recording("193615508".into()))));
        assert_eq!(k("https://www.bbv-tv.net/program/daserste/210177916"), Some(("BBVTV", Kind::Video("210177916".into()))));
        assert_eq!(k("https://www.vtxtv.ch/channels/german?channel=srf_zwei"), Some(("VTXTV", Kind::Live("srf_zwei".into()))));
        assert_eq!(k("https://iptv.glattvision.ch/program/daserste/210177916"), Some(("GlattvisionTV", Kind::Video("210177916".into()))));
        assert_eq!(k("https://www.saktv.ch/live/srf1"), Some(("SAKTV", Kind::Live("srf1".into()))));
        assert_eq!(k("https://tvonline.ewe.de/program/daserste/210177916"), Some(("EWETV", Kind::Video("210177916".into()))));
        assert_eq!(k("https://www.quantum-tv.com/recordings?recording=1"), Some(("QuantumTV", Kind::Recording("1".into()))));
        assert_eq!(k("https://tvonline.osnatel.de/live/srf1"), Some(("OsnatelTV", Kind::Live("srf1".into()))));
        assert_eq!(k("https://www.1und1.tv/program/daserste/210177916"), Some(("EinsUndEinsTV", Kind::Video("210177916".into()))));
        assert_eq!(k("https://tv.salt.ch/live/srf1"), Some(("SaltTV", Kind::Live("srf1".into()))));
        assert_eq!(k("https://netplus.tv/vod/movies/7521"), None);
        assert_eq!(k("https://zattoo.com/"), None);
        assert_eq!(k("https://zattoo.com/program/zdf"), None);
        assert_eq!(k("https://notzattoo.com/live/srf1"), None);
    }

    #[test]
    fn watch_answers() {
        let d = json!({"stream":{"watch_urls":[
            {"url":"https://z.zahs.tv/a.mpd","maxrate":5000,"audio_channel":"A"},
            {"url":"https://z.zahs.tv/b.mpd","maxrate":5000,"audio_channel":"B"},
            {"url":"https://z.zahs.tv/c.mpd","license_url":"https://lic"}]}});
        let (f, drm) = watch_formats(&d, "dash");
        assert_eq!(f.len(), 2);
        assert_eq!(f[0].format_id, "dash-5000-A");
        assert_eq!(f[0].preference, Some(1));
        assert!(drm);
        let (f, drm) = watch_formats(&json!({}), "hls7");
        assert!(f.is_empty() && !drm);
    }
}
