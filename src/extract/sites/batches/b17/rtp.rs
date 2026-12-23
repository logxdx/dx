//! RTP Play (`rtp.pt/play/[<brand>/]p<programme>/e<episode>[/<slug>/<asset>]`). First the RTP Play API (a guest token
//! from the token manager, then `get-episode` with its assets: a multi-part episode is a playlist of its parts), then,
//! as yt-dlp falls back, the page's `RTPPlayer({... file: ...})` (its obfuscated `atob(decodeURIComponent([...]))`
//! strings decoded). FairPlay/Widevine paths are swapped for their clear HLS/DASH twins as yt-dlp does.

use crate::extract::util::{base64_decode, date_from_unix, json_ld, meta, unix_from_iso, url_ext};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle};
use serde_json::Value;
use std::collections::BTreeMap;

pub fn matches(url: &str) -> bool {
    parse(url).is_some()
}

/// (programme `p…`, episode `e…`, asset id).
fn parse(url: &str) -> Option<(String, String, Option<String>)> {
    let re = crate::extract::util::regex_cached(r"^https?://(?:www\.)?rtp\.pt/play/(?:[^/#?]+/)?(p\d+)/(e\d+)(?:/[^/#?]+/(\d+))?").ok()?;
    let c = re.captures(url)?;
    Some((c[1].to_string(), c[2].to_string(), c.get(3).map(|m| m.as_str().to_string())))
}

fn cleanup(u: &str) -> Option<String> {
    if crate::extract::util::host(u) == "streaming-ondemand.rtp.pt" {
        return None;
    }
    Some(u.replace("/drm-fps/", "/hls/").replace("/drm-dash/", "/dash/"))
}

fn formats_from(urls: &[String]) -> Vec<Format> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for u in urls.iter().filter(|u| u.starts_with("http") || u.starts_with("//")).filter_map(|u| cleanup(&crate::extract::util::abs_url(u))) {
        if !seen.insert(u.clone()) {
            continue;
        }
        match url_ext(&u).as_deref() {
            Some("m3u8") => out.push(Format::hls("hls", &u)),
            Some("mpd") => out.push(Format::dash("dash", &u)),
            e => out.push(Format::http("http", &u, e.unwrap_or("mp4"))),
        }
    }
    out
}

/// `atob(decodeURIComponent(["a","b"].join("")))` replaced by the JSON string it makes.
fn unobfuscate(js: &str) -> String {
    let re = crate::extract::util::regex_cached(r#"(?s)atob\s*\(\s*decodeURIComponent\s*\(\s*(\[[0-9A-Za-z%,'"]*\])\s*\.\s*join\(\s*(?:""|'')\s*\)\s*\)\s*\)"#).unwrap();
    re.replace_all(js, |c: &regex::Captures| {
        let parts: Vec<String> = serde_json::from_str(&c[1].replace('\'', "\"")).unwrap_or_default();
        let joined = parts.concat();
        let unq = percent_decode(&joined);
        let bytes = base64_decode(&unq).unwrap_or_default();
        // ISO-8859-1, as yt-dlp decodes it.
        let s: String = bytes.iter().map(|&b| b as char).collect();
        Value::String(s).to_string()
    })
    .into_owned()
}

fn percent_decode(s: &str) -> String {
    url::form_urlencoded::parse(format!("x={}", s.replace('+', "%2B")).as_bytes()).next().map(|(_, v)| v.into_owned()).unwrap_or_default()
}

/// The media links of the page's player (the last `var f = …` or `RTPPlayer({… file: …})`).
fn page_media_urls(html: &str) -> Vec<String> {
    let re = crate::extract::util::regex_cached(r#"(?:var\s+f\s*=|RTPPlayer\(\{[^}]+file:)\s*(\{[^}]+\}|"[^"]+")"#).unwrap();
    let Some(last) = re.captures_iter(html).last() else { return vec![] };
    let raw = &last[1];
    if raw.starts_with('"') {
        return serde_json::from_str::<String>(raw).into_iter().collect();
    }
    let json = super::common::js_to_json(&unobfuscate(raw));
    match serde_json::from_str::<Value>(&json) {
        Ok(Value::Object(o)) => o.values().filter_map(|v| v.as_str().map(str::to_string)).collect(),
        _ => vec![],
    }
}

/// The page's `vtt: [['PT','Português','https://….vtt']]` list.
fn page_subtitles(html: &str) -> BTreeMap<String, Vec<Subtitle>> {
    let mut out: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    let re = crate::extract::util::regex_cached(r#"\[\s*'([^']*)'\s*,\s*'([^']*)'\s*,\s*'(https?://[^']+\.vtt)'\s*\]"#).unwrap();
    if let Some(i) = html.find("vtt:") {
        let seg = &html[i..html.len().min(i + 4000)];
        let seg = &seg[..seg.find("]]").map(|j| j + 2).unwrap_or(seg.len())];
        for c in re.captures_iter(seg) {
            out.entry(c[1].to_lowercase()).or_default().push(Subtitle { url: c[3].into(), ext: "vtt".into(), name: Some(c[2].into()) });
        }
    }
    out
}

const UA_HEADERS: [(&str, &str); 4] = [
    ("Accept", "*/*"),
    ("rtp-play-auth", "RTPPLAY_MOBILE_IOS"),
    ("rtp-play-auth-hash", "fac9c328b2f27e26e03d7f8942d66c05b3e59371e16c2a079f5c83cc801bd3ee"),
    ("rtp-play-auth-timestamp", "2145973229682"),
];

async fn from_api(http: &Http, url: &str, prog: &str, ep: &str, asset: Option<&str>) -> Option<Extracted> {
    let tok = http.get_json("https://rtpplayapi.rtp.pt/play/api/2/token-manager", &UA_HEADERS).await.ok()?;
    let token = tok["token"]["token"].as_str()?;
    let auth = format!("Bearer {token}");
    let api = format!("https://www.rtp.pt/play/api/1/get-episode/{}/{}?include_assets=true&include_webparams=true", &prog[1..], &ep[1..]);
    let d = http.get_json(&api, &[("Accept", "*/*"), ("Authorization", &auth)]).await.ok()?;
    let r = &d["result"];
    let e = &r["episode"];
    let nonempty = |v: &Value| v.as_str().filter(|s| !s.is_empty()).map(str::to_string);
    let title = nonempty(&e["episode_title"]).or_else(|| nonempty(&e["program_title"])).unwrap_or_else(|| ep.to_string());
    let assets: Vec<&Value> = r["assets"].as_array()?.iter().filter(|a| !a["asset_id"].is_null()).collect();
    let aid = |a: &Value| a["asset_id"].as_str().map(str::to_string).unwrap_or_else(|| a["asset_id"].to_string());
    let media = |a: &Value| {
        let au = &a["asset_url"];
        let urls: Vec<String> = [&au["hls"]["stream_url"], &au["dash"]["stream_url"], &au["multibitrate"]["url_hls"], &au["multibitrate"]["url_dash"]]
            .iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect();
        let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
        for s in au["subtitles"]["vtt_list"].as_array().into_iter().flatten() {
            if let Some(f) = s["file"].as_str().filter(|f| f.starts_with("http")) {
                subtitles.entry(s["code"].as_str().unwrap_or("pt").to_string()).or_default().push(Subtitle { url: f.into(), ext: "vtt".into(), name: s["language"].as_str().map(str::to_string) });
            }
        }
        Media {
            id: aid(a),
            title: title.clone(),
            extractor: "RTP".into(),
            webpage_url: a["web"]["url"].as_str().map(str::to_string).unwrap_or_else(|| url.to_string()),
            channel: nonempty(&e["program_title"]),
            formats: formats_from(&urls),
            subtitles,
            ..Default::default()
        }
    };
    if let Some(want) = asset {
        return assets.iter().find(|a| aid(a) == want).map(|a| Extracted::Video(media(a)));
    }
    match assets.as_slice() {
        [] => None,
        [one] => Some(Extracted::Video(media(one))),
        many => {
            let base = url.split(['?', '#']).next().unwrap_or(url).trim_end_matches('/');
            // A part's own link is the episode link with its asset id (`.../<slug>/<asset>`).
            let slug = if base.rsplit('/').next().is_some_and(|s| s.starts_with('e')) { format!("{base}/x") } else { base.to_string() };
            let entries = many
                .iter()
                .map(|a| Entry { url: a["web"]["url"].as_str().map(str::to_string).unwrap_or_else(|| format!("{slug}/{}", aid(a))), id: Some(aid(a)), title: Some(title.clone()), ..Default::default() })
                .collect();
            Some(Extracted::Playlist(Playlist { id: ep.to_string(), title, extractor: "RTP".into(), webpage_url: url.to_string(), entries, ..Default::default() }))
        }
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (prog, ep, asset) = parse(url).ok_or_else(|| ExtractError::unsupported(url))?;
    if let Some(x) = from_api(http, url, &prog, &ep, asset.as_deref()).await {
        if let Extracted::Video(m) = &x {
            if m.formats.is_empty() {
                return Err(ExtractError::drm("RTP"));
            }
        }
        return Ok(x);
    }
    let (_, html) = http.get_text(url, &[]).await?;
    let id = match asset {
        Some(a) => a,
        None => crate::extract::util::regex_cached(r#"\basset_id\s*:\s*"(\d+)""#).unwrap().captures(&html).map(|c| c[1].to_string()).unwrap_or_else(|| ep.clone()),
    };
    let formats = formats_from(&page_media_urls(&html));
    if formats.is_empty() {
        if html.contains("drm: true") {
            return Err(ExtractError::drm("RTP"));
        }
        return Err(ExtractError::unavailable("RTP: no stream on this page"));
    }
    let ld = json_ld(&html).into_iter().find(|o| o["@type"] == "VideoObject").unwrap_or_default();
    let ts = ld["uploadDate"].as_str().and_then(unix_from_iso);
    let title = ld["name"]
        .as_str()
        .map(str::to_string)
        .or_else(|| meta(&html, &["og:title", "twitter:title"]))
        .unwrap_or_else(|| id.clone());
    Ok(Extracted::Video(Media {
        id,
        title,
        extractor: "RTP".into(),
        webpage_url: url.to_string(),
        description: ld["description"].as_str().map(str::to_string),
        thumbnail: ld["thumbnailURL"].as_str().or(ld["thumbnailUrl"].as_str()).map(str::to_string),
        duration: ld["duration"].as_str().and_then(crate::extract::util::parse_duration),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        subtitles: page_subtitles(&html),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(parse("http://www.rtp.pt/play/p405/e174042/paixoes-cruzadas"), Some(("p405".into(), "e174042".into(), None)));
        assert_eq!(parse("https://www.rtp.pt/play/zigzag/p13166/e757904/25-curiosidades-25-de-abril"), Some(("p13166".into(), "e757904".into(), None)));
        assert_eq!(
            parse("https://www.rtp.pt/play/p14335/e877072/a-nossa-tarde/1364744"),
            Some(("p14335".into(), "e877072".into(), Some("1364744".into())))
        );
        assert_eq!(parse("https://www.rtp.pt/play/"), None);
    }

    #[test]
    fn player_files() {
        let html = r#"RTPPlayer({ id: "x", file: {hls : "https://streaming-vod.rtp.pt/hls/a.mp4/master.m3u8" }, vtt: [['PT','Português','https://cdn/a.vtt']], })"#;
        assert_eq!(page_media_urls(html), vec!["https://streaming-vod.rtp.pt/hls/a.mp4/master.m3u8".to_string()]);
        assert_eq!(page_subtitles(html)["pt"][0].url, "https://cdn/a.vtt");
        // "https://x/y.m3u8" base64-encoded, split and percent-encoded the way the page obfuscates it.
        let ob = r#"var f = {hls: atob(decodeURIComponent(["aHR0cHM6Ly94L3kubTN1OA","%3D%3D"].join("")))}"#;
        assert_eq!(page_media_urls(ob), vec!["https://x/y.m3u8".to_string()]);
        assert!(cleanup("https://streaming-ondemand.rtp.pt/x.m3u8").is_none());
        assert_eq!(cleanup("https://a/drm-fps/x.m3u8").as_deref(), Some("https://a/hls/x.m3u8"));
    }
}
