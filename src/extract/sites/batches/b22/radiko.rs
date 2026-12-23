//! radiko (`radiko.jp/#!/ts/<station>/<yyyymmddhhmmss>` time-free programmes, `radiko.jp/#!/live/<station>` live
//! stations), as yt-dlp's Radiko and RadikoRadio. The player authenticates in two steps: `auth1` hands out a token and
//! a slice (offset, length) of the fixed key its `playerCommon.js` ships in the open; `auth2` takes that slice, base64,
//! and answers the listener's area, or `OUT` outside Japan (GEO_BLOCKED: radiko is Japan-only and dx does not
//! bypass that). The station's weekly programme XML gives the show, the stream XML its HLS playlist links.

use super::common::{b64, clean_html, rand_str, rx, search};
use crate::extract::util::{date_from_unix, enc};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

/// The full key the player shipped when yt-dlp last read it (used only if `playerCommon.js` cannot be read).
const KNOWN_FULL_KEY: &str = "bcd151073c03b352e1ef2fd66c32209da9ca0afa";
const JST: i64 = 9 * 3600;

/// Hosts whose time-free playlists the player avoids (yt-dlp's "not preferred").
const TF_AVOID: [&str; 6] = [
    "https://c-rpaa.smartstream.ne.jp",
    "https://si-c-radiko.smartstream.ne.jp",
    "https://tf-f-rpaa-radiko.smartstream.ne.jp",
    "https://tf-c-rpaa-radiko.smartstream.ne.jp",
    "https://si-f-radiko.smartstream.ne.jp",
    "https://rpaa.smartstream.ne.jp",
];
/// Hosts that always serve the live stream.
const LIVE_HOSTS: [&str; 1] = ["https://c-radiko.smartstream.ne.jp"];

#[derive(Debug, PartialEq)]
enum Kind {
    TimeFree { station: String, time: String },
    Live(String),
}

fn kind(url: &str) -> Option<Kind> {
    if let Some(c) = rx(r"^https?://(?:www\.)?radiko\.jp/#!/ts/([A-Z0-9-]+)/(\d+)").captures(url) {
        return Some(Kind::TimeFree { station: c[1].to_string(), time: c[2].to_string() });
    }
    rx(r"^https?://(?:www\.)?radiko\.jp/#!/live/([A-Z0-9-]+)").captures(url).map(|c| Kind::Live(c[1].to_string()))
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// `20210425101300` read as a UTC time (the wall clock of JST, as radiko's own times are compared).
fn wall_clock(s: &str) -> Option<i64> {
    let s = s.get(..14).filter(|s| s.bytes().all(|b| b.is_ascii_digit()))?;
    crate::extract::util::unix_from_iso(&format!("{}-{}-{}T{}:{}:{}Z", &s[0..4], &s[4..6], &s[6..8], &s[8..10], &s[10..12], &s[12..14]))
}

/// The `auth2` partial key: bytes `offset..offset+len` of the full key, base64.
fn partial_key(full: &str, offset: usize, len: usize) -> Option<String> {
    full.as_bytes().get(offset..offset + len).map(b64)
}

async fn full_key(http: &Http) -> String {
    match http.get_text("https://radiko.jp/apps/js/playerCommon.js", &[]).await {
        Ok((_, js)) => search(&js, &[r#"RadikoJSPlayer\([^,]*,\s*['"]pc_html5['"],\s*['"]([0-9a-f]+)['"],\s*\{"#]),
        Err(_) => None,
    }
    .unwrap_or_else(|| KNOWN_FULL_KEY.to_string())
}

/// (auth token, area id).
async fn auth(http: &Http) -> Result<(String, String)> {
    let mut h = reqwest::header::HeaderMap::new();
    for (k, v) in [("x-radiko-app", "pc_html5"), ("x-radiko-app-version", "0.0.1"), ("x-radiko-device", "pc"), ("x-radiko-user", "dummy_user")] {
        h.insert(k, reqwest::header::HeaderValue::from_static(v));
    }
    h.insert(reqwest::header::USER_AGENT, reqwest::header::HeaderValue::from_str(&http.user_agent).unwrap_or(reqwest::header::HeaderValue::from_static("dx")));
    let r = http
        .client()
        .get("https://radiko.jp/v2/api/auth1")
        .headers(h)
        .send()
        .await
        .map_err(|e| ExtractError::new("NETWORK", format!("radiko auth1: {e}")))?;
    let hv = |k: &str| r.headers().get(k).and_then(|v| v.to_str().ok()).map(str::to_string);
    let token = hv("x-radiko-authtoken").ok_or_else(|| ExtractError::parse("radiko: auth1 gave no token"))?;
    let len: usize = hv("x-radiko-keylength").and_then(|v| v.parse().ok()).ok_or_else(|| ExtractError::parse("radiko: auth1 gave no key length"))?;
    let off: usize = hv("x-radiko-keyoffset").and_then(|v| v.parse().ok()).ok_or_else(|| ExtractError::parse("radiko: auth1 gave no key offset"))?;
    let key = full_key(http).await;
    let partial = partial_key(&key, off, len).ok_or_else(|| ExtractError::parse("radiko: the key slice is out of range"))?;
    let (_, body) = http
        .get_text(
            "https://radiko.jp/v2/api/auth2",
            &[("x-radiko-device", "pc"), ("x-radiko-user", "dummy_user"), ("x-radiko-authtoken", &token), ("x-radiko-partialkey", &partial)],
        )
        .await?;
    let area = body.split(',').next().unwrap_or("").trim().to_string();
    if area == "OUT" || area.is_empty() {
        return Err(ExtractError::new("GEO_BLOCKED", "radiko: this service is only available in Japan"));
    }
    Ok((token, area))
}

struct Prog {
    title: Option<String>,
    info: Option<String>,
    performers: Option<String>,
    ft: String,
    to: String,
    station_name: Option<String>,
}

/// The programme of `station` airing at `cursor` (wall clock, see [`wall_clock`]).
fn find_program(xml: &str, cursor: i64) -> Option<Prog> {
    let doc = roxmltree::Document::parse(xml).ok()?;
    let station_name = doc.descendants().find(|n| n.has_tag_name("name")).and_then(|n| n.text()).map(str::to_string);
    let p = doc.descendants().filter(|n| n.has_tag_name("prog")).find(|p| {
        let (Some(ft), Some(to)) = (p.attribute("ft").and_then(wall_clock), p.attribute("to").and_then(wall_clock)) else { return false };
        ft <= cursor && cursor < to
    })?;
    let child = |name: &str| p.children().find(|c| c.has_tag_name(name)).and_then(|c| c.text()).map(str::to_string);
    Some(Prog {
        title: child("title"),
        info: child("info").map(|i| clean_html(&i)).filter(|i| !i.is_empty()),
        performers: child("pfm").filter(|s| !s.trim().is_empty()),
        ft: p.attribute("ft")?.to_string(),
        to: p.attribute("to")?.to_string(),
        station_name,
    })
}

/// The `playlist_create_url`s of the stream XML for time-free (`timefree="1"`) or live (`"0"`).
fn playlist_urls(xml: &str, timefree: bool) -> Vec<String> {
    let Ok(doc) = roxmltree::Document::parse(xml) else { return Vec::new() };
    let want = if timefree { "1" } else { "0" };
    let mut out: Vec<String> = Vec::new();
    for u in doc.descendants().filter(|n| n.has_tag_name("url") && n.attribute("timefree") == Some(want)) {
        if let Some(t) = u.children().find(|c| c.has_tag_name("playlist_create_url")).and_then(|c| c.text()) {
            if !out.iter().any(|o| o == t) {
                out.push(t.to_string());
            }
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let k = kind(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (station, cursor, on_air) = match &k {
        Kind::TimeFree { station, time } => (station.clone(), wall_clock(time).ok_or_else(|| ExtractError::parse("radiko: bad time in the link"))?, false),
        Kind::Live(s) => (s.clone(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0) + JST, true),
    };
    let (_, weekly) = http.get_text(&format!("https://radiko.jp/v3/program/station/weekly/{station}.xml"), &[]).await?;
    let prog = find_program(&weekly, cursor).ok_or_else(|| ExtractError::unavailable("radiko: cannot identify the radio programme to download"))?;
    let (token, area) = auth(http).await?;
    let (_, streams) = http.get_text(&format!("https://radiko.jp/v3/station/stream/pc_html5/{station}.xml"), &[]).await?;
    let mut formats = Vec::new();
    for pcu in playlist_urls(&streams, !on_air) {
        let mut q: Vec<(String, String)> = vec![("station_id".into(), station.clone())];
        if let Kind::TimeFree { time, .. } = &k {
            for (a, b) in [("start_at", &prog.ft), ("ft", &prog.ft), ("end_at", &prog.to), ("to", &prog.to), ("seek", time)] {
                q.push((a.into(), b.clone()));
            }
        }
        q.push(("l".into(), "15".into()));
        q.push(("lsid".into(), rand_str("0123456789abcdef", 32)));
        q.push(("type".into(), "b".into()));
        let qs: Vec<String> = q.iter().map(|(a, b)| format!("{a}={}", enc(b))).collect();
        let sep = if pcu.contains('?') { '&' } else { '?' };
        let domain = crate::extract::util::host(&pcu);
        let mut f = Format::hls(&domain, &format!("{pcu}{sep}{}", qs.join("&")))
            .header("X-Radiko-AreaId", &area)
            .header("X-Radiko-AuthToken", &token);
        f.ext = "m4a".into();
        f.vcodec = Some("none".into());
        if (on_air ^ LIVE_HOSTS.iter().any(|h| pcu.starts_with(h))) || (!on_air && TF_AVOID.iter().any(|h| pcu.starts_with(h))) {
            f.preference = Some(-100);
            f.format_note = Some("not preferred".into());
        }
        formats.push(f);
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("radiko: the station lists no stream"));
    }
    let id = match &k {
        Kind::TimeFree { station, time } => format!("{station}-{time}"),
        Kind::Live(s) => s.clone(),
    };
    let ts = if on_air { wall_clock(&prog.ft) } else { Some(cursor) }.map(|t| t - JST);
    let duration = match (wall_clock(&prog.ft), wall_clock(&prog.to)) {
        (Some(a), Some(b)) if !on_air => Some((b - a) as f64),
        _ => None,
    };
    Ok(Extracted::Video(Media {
        title: prog.title.clone().unwrap_or_else(|| id.clone()),
        id,
        extractor: if on_air { "RadikoRadio" } else { "Radiko" }.into(),
        webpage_url: url.to_string(),
        description: prog.info,
        uploader: prog.station_name,
        uploader_id: Some(station),
        channel: prog.performers,
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration,
        is_live: Some(true),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(kind("https://radiko.jp/#!/ts/QRR/20210425101300"), Some(Kind::TimeFree { station: "QRR".into(), time: "20210425101300".into() }));
        assert_eq!(kind("https://radiko.jp/#!/ts/JOAK-FM/20210509090000").is_some(), true);
        assert_eq!(kind("https://radiko.jp/#!/live/FMT"), Some(Kind::Live("FMT".into())));
        assert!(!matches("https://radiko.jp/"));
    }

    #[test]
    fn key_and_programme() {
        assert_eq!(partial_key(KNOWN_FULL_KEY, 13, 16).as_deref(), Some(b64(&KNOWN_FULL_KEY.as_bytes()[13..29]).as_str()));
        assert!(partial_key(KNOWN_FULL_KEY, 30, 16).is_none());
        let xml = r#"<radiko><stations><station id="QRR"><name>文化放送</name><progs>
            <prog ft="20210425100000" to="20210425110000"><title>Show A</title><pfm>X／Y</pfm><info>&lt;b&gt;hi&lt;/b&gt;</info></prog>
            <prog ft="20210425110000" to="20210425120000"><title>Show B</title></prog></progs></station></stations></radiko>"#;
        let p = find_program(xml, wall_clock("20210425101300").unwrap()).unwrap();
        assert_eq!((p.title.as_deref(), p.ft.as_str(), p.station_name.as_deref()), (Some("Show A"), "20210425100000", Some("文化放送")));
        assert_eq!(p.info.as_deref(), Some("hi"));
        let streams = r#"<urls><url timefree="1"><playlist_create_url>https://radiko.jp/v2/api/ts/playlist.m3u8</playlist_create_url></url>
            <url timefree="0"><playlist_create_url>https://c-radiko.smartstream.ne.jp/QRR/_definst_/simul-stream.stream/playlist.m3u8</playlist_create_url></url></urls>"#;
        assert_eq!(playlist_urls(streams, true), vec!["https://radiko.jp/v2/api/ts/playlist.m3u8"]);
    }
}
