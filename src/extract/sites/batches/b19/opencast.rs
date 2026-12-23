//! Opencast, the lecture-recording platform many universities host (yt-dlp's instance list: Ruhr-Uni Bochum, KIT,
//! Münster, Heidelberg, Harvard DCE, UCT, ...): episodes (`<host>/paella*/ui/watch.html?id=<uuid>`) through the
//! instance's search API, every track as a format; series (`/engage/ui/index.html?epFrom=<uuid>`,
//! `/ltitools/index.html?series=<uuid>`) as playlists.

use crate::extract::util::{date_from_unix, jnum, jstr, query_param, unix_from_iso, url_ext};
use crate::extract::{ExtractError, Extracted, Entry, Format, Http, Media, Playlist, Result};
use serde_json::Value;

/// yt-dlp's Opencast instances (host, or host:port).
const INSTANCES: &[&str] = &[
    "opencast.informatik.kit.edu",
    "electures.uni-muenster.de",
    "oc-presentation.ltcc.tuwien.ac.at",
    "medien.ph-noe.ac.at",
    "oc-video.ruhr-uni-bochum.de",
    "oc-video1.ruhr-uni-bochum.de",
    "opencast.informatik.uni-goettingen.de",
    "heicast.uni-heidelberg.de",
    "opencast.hawk.de:8080",
    "opencast.hs-osnabrueck.de",
    "opencast.uni-koeln.de",
    "media.opencast.hochschule-rhein-waal.de",
    "matterhorn.dce.harvard.edu",
    "hs-harz.opencast.uni-halle.de",
    "videocampus.urz.uni-leipzig.de",
    "media.uct.ac.za",
    "vid.igb.illinois.edu",
    "cursosabertos.c3sl.ufpr.br",
    "mcmedia.missioncollege.org",
    "clases.odon.edu.uy",
    "oc-p.uni-jena.de",
];

#[derive(Debug, PartialEq)]
enum Kind {
    Episode,
    Series,
}

/// The instance authority (`host[:port]`), the kind of page and its UUID.
fn parse(url: &str) -> Option<(String, Kind, String)> {
    let u = url::Url::parse(url).ok()?;
    if !matches!(u.scheme(), "http" | "https") {
        return None;
    }
    let host = u.host_str()?.to_ascii_lowercase();
    let auth = match u.port() {
        Some(p) => format!("{host}:{p}"),
        None => host.clone(),
    };
    let virtuos = host.strip_prefix("video").and_then(|r| r.split_once(".virtuos.uni-osnabrueck.de")).is_some_and(|(n, rest)| {
        rest.is_empty() && !n.is_empty() && n.chars().all(|c| c.is_ascii_digit())
    });
    if !(INSTANCES.contains(&auth.as_str()) || virtuos && u.port().is_none()) {
        return None;
    }
    let path = u.path();
    let paella = path
        .strip_prefix("/paella")
        .and_then(|r| r.trim_start_matches(|c: char| c.is_ascii_digit()).strip_prefix("/ui/watch.html"))
        .is_some_and(str::is_empty);
    let (kind, key) = if paella {
        (Kind::Episode, "id")
    } else if path == "/engage/ui/index.html" {
        (Kind::Series, "epFrom")
    } else if path == "/ltitools/index.html" {
        (Kind::Series, "series")
    } else {
        return None;
    };
    let id = query_param(url, key).filter(|i| is_uuid(i))?;
    Some((auth, kind, id))
}

fn is_uuid(s: &str) -> bool {
    let parts: Vec<&str> = s.split('-').collect();
    parts.iter().map(|p| p.len()).eq([8, 4, 4, 4, 12]) && parts.iter().all(|p| p.chars().all(|c| c.is_ascii_hexdigit()))
}

pub fn matches(url: &str) -> bool {
    parse(url).is_some()
}

/// `v` as a list (Opencast's JSON gives a lone object where there is one item).
fn items(v: Option<&Value>) -> Vec<&Value> {
    match v {
        Some(Value::Array(a)) => a.iter().collect(),
        Some(o @ Value::Object(_)) => vec![o],
        _ => Vec::new(),
    }
}

/// The search answer's results (`search-results.result` on old servers, `result` on new ones).
fn results(d: &Value) -> Vec<&Value> {
    let r = items(d.pointer("/search-results/result"));
    if r.is_empty() {
        items(d.get("result"))
    } else {
        r
    }
}

fn vcodec(name: &str) -> String {
    let n = name.to_ascii_lowercase();
    if n.contains("h.264") || n.contains("avc") {
        "avc1".into()
    } else if n.contains("hevc") || n.contains("h.265") {
        "hevc".into()
    } else if n.contains("vp9") {
        "vp9".into()
    } else if n.contains("vp8") {
        "vp8".into()
    } else if n.contains("av1") {
        "av01".into()
    } else {
        n
    }
}

fn acodec(name: &str) -> String {
    let n = name.to_ascii_lowercase();
    if n.contains("aac") {
        "mp4a.40.2".into()
    } else if n.contains("mp3") || n.contains("layer 3") {
        "mp3".into()
    } else if n.contains("opus") {
        "opus".into()
    } else if n.contains("vorbis") {
        "vorbis".into()
    } else {
        n
    }
}

/// The formats of a mediapackage's tracks.
fn formats(mp: &Value) -> Vec<Format> {
    let mut out: Vec<Format> = Vec::new();
    for t in items(mp.pointer("/media/track")) {
        let Some(href) = jstr(t, &["url"]) else { continue };
        let ext = url_ext(&href).unwrap_or_default();
        let transport = jstr(t, &["transport"]).unwrap_or_default();
        let kind = jstr(t, &["type"]).and_then(|k| k.split('/').next().map(str::to_string)).unwrap_or_else(|| "track".into());
        let mut f = if transport == "DASH" || ext == "mpd" {
            Format::dash(&format!("{kind}-dash"), &href)
        } else if transport == "HLS" || ext == "m3u8" {
            Format::hls(&format!("{kind}-hls"), &href)
        } else if matches!(transport.as_str(), "HDS" | "SMOOTH" | "RTMP") || matches!(ext.as_str(), "f4m" | "smil") || !href.starts_with("http") {
            continue; // Flash-era and Smooth Streaming deliveries dx doesn't download.
        } else {
            let mut f = Format::http("", &href, if ext.is_empty() { "mp4" } else { &ext });
            if let Some(v) = t.get("video").filter(|v| v.is_object()) {
                if let Some((w, h)) = jstr(v, &["resolution"]).and_then(|r| {
                    let (w, h) = r.split_once('x')?;
                    Some((w.trim().parse().ok()?, h.trim().parse().ok()?))
                }) {
                    f.width = Some(w);
                    f.height = Some(h);
                }
                f.fps = jnum(v, &["framerate"]).filter(|x| *x > 0.0).map(f64::trunc);
                f.vcodec = jstr(v, &["encoder", "type"]).map(|c| vcodec(&c));
                f.tbr = jnum(v, &["bitrate"]).map(|b| (b / 1000.0).trunc());
            } else {
                f.vcodec = Some("none".into());
            }
            if let Some(a) = t.get("audio").filter(|a| a.is_object()) {
                f.acodec = jstr(a, &["encoder", "type"]).map(|c| acodec(&c));
                f.abr = jnum(a, &["bitrate"]).map(|b| (b / 1000.0).trunc());
                f.asr = jnum(a, &["samplingrate"]).map(|x| x as u32);
                f.tbr = match (f.tbr, f.abr) {
                    (Some(v), Some(a)) => Some(v + a),
                    (v, a) => v.or(a),
                };
            } else {
                f.acodec = Some("none".into());
            }
            f.format_note = Some(transport.clone()).filter(|t| !t.is_empty());
            let q = match (f.height, f.is_audio_only()) {
                (Some(h), _) => format!("{h}p"),
                (None, true) => "audio".into(),
                _ => ext.clone(),
            };
            f.format_id = format!("{kind}-{q}");
            f
        };
        // Unique ids: the same rendition can be listed for several deliveries.
        let base = f.format_id.clone();
        let mut n = 1;
        while out.iter().any(|o| o.format_id == f.format_id) {
            n += 1;
            f.format_id = format!("{base}-{n}");
        }
        out.push(f);
    }
    out
}

fn media(mp: &Value, page: &str) -> Result<Media> {
    let id = jstr(mp, &["id"]).ok_or_else(|| ExtractError::parse("Opencast: episode without an id"))?;
    let formats = formats(mp);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Opencast: this episode has no downloadable track"));
    }
    let ts = jstr(mp, &["start"]).and_then(|s| unix_from_iso(&s));
    let creator = match mp.pointer("/creators/creator") {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Array(a)) => Some(a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")).filter(|s| !s.is_empty()),
        _ => None,
    };
    let thumbnail = items(mp.pointer("/attachments/attachment"))
        .into_iter()
        .filter(|a| jstr(a, &["mimetype"]).is_some_and(|m| m.starts_with("image/")))
        .find_map(|a| jstr(a, &["url"]));
    Ok(Media {
        title: jstr(mp, &["title"]).unwrap_or_else(|| id.clone()),
        id,
        extractor: "Opencast".into(),
        webpage_url: page.into(),
        uploader: creator,
        playlist: jstr(mp, &["seriestitle"]),
        playlist_id: jstr(mp, &["series"]),
        duration: jnum(mp, &["duration"]).map(|d| d / 1000.0).filter(|d| *d > 0.0),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnail,
        formats,
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (host, kind, id) = parse(url).ok_or_else(|| ExtractError::unsupported(url))?;
    if kind == Kind::Episode {
        let d = http.get_json(&format!("https://{host}/search/episode.json?id={id}"), &[]).await?;
        let mp = results(&d)
            .into_iter()
            .filter_map(|r| r.get("mediapackage").filter(|m| m.is_object()))
            .next()
            .ok_or_else(|| ExtractError::unavailable("Opencast: episode not found (it may be private)"))?;
        return Ok(Extracted::Video(media(mp, url)?));
    }
    let mut entries = Vec::new();
    let mut title = None;
    let mut offset = 0usize;
    loop {
        let d = http.get_json(&format!("https://{host}/search/episode.json?sid={id}&limit=100&offset={offset}"), &[]).await?;
        let rs = results(&d);
        let n = rs.len();
        for mp in rs.into_iter().filter_map(|r| r.get("mediapackage").filter(|m| m.is_object())) {
            let Some(eid) = jstr(mp, &["id"]) else { continue };
            title = title.or_else(|| jstr(mp, &["seriestitle"]));
            entries.push(Entry {
                url: format!("https://{host}/paella/ui/watch.html?id={eid}"),
                id: Some(eid),
                title: jstr(mp, &["title"]),
                duration: jnum(mp, &["duration"]).map(|d| d / 1000.0).filter(|d| *d > 0.0),
                ..Default::default()
            });
        }
        offset += n;
        let total = jnum(&d, &["total"]).or_else(|| jnum(&d, &["search-results", "total"])).map(|t| t as usize);
        if n == 0 || total.is_none_or(|t| offset >= t) || offset > 10_000 {
            break;
        }
    }
    if entries.is_empty() {
        return Err(ExtractError::unavailable("Opencast: this series has no published episodes"));
    }
    Ok(Extracted::Playlist(Playlist {
        title: title.unwrap_or_else(|| id.clone()),
        id,
        extractor: "OpencastPlaylist".into(),
        webpage_url: url.to_string(),
        entries,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls() {
        let ep = "ed063cd5-72c8-46b5-a60a-569243edcea8";
        assert_eq!(
            parse(&format!("https://oc-video1.ruhr-uni-bochum.de/paella/ui/watch.html?id={ep}")),
            Some(("oc-video1.ruhr-uni-bochum.de".into(), Kind::Episode, ep.into()))
        );
        assert_eq!(parse(&format!("https://heicast.uni-heidelberg.de/paella7/ui/watch.html?x=1&id={ep}")).map(|p| p.1), Some(Kind::Episode));
        let s = "cf68a4a1-36b1-4a53-a6ba-61af5705a0d0";
        assert_eq!(parse(&format!("https://oc-video1.ruhr-uni-bochum.de/engage/ui/index.html?epFrom={s}")).map(|p| p.1), Some(Kind::Series));
        assert_eq!(
            parse(&format!("https://oc-video1.ruhr-uni-bochum.de/ltitools/index.html?subtool=series&series={s}&lng=de")).map(|p| p.1),
            Some(Kind::Series)
        );
        assert_eq!(parse(&format!("https://opencast.hawk.de:8080/paella/ui/watch.html?id={ep}")).map(|p| p.0), Some("opencast.hawk.de:8080".into()));
        assert!(parse(&format!("https://video4.virtuos.uni-osnabrueck.de/paella/ui/watch.html?id={ep}")).is_some());
        assert!(parse(&format!("https://example.org/paella/ui/watch.html?id={ep}")).is_none());
        assert!(parse("https://oc-video1.ruhr-uni-bochum.de/paella/ui/watch.html?id=nope").is_none());
    }

    #[test]
    fn tracks() {
        let mp = json!({"id":"x","title":"T","start":"2021-05-03T10:27:51Z","duration":717760.0,"seriestitle":"S",
            "creators":{"creator":"A"},
            "media":{"track":[
                {"type":"presenter/delivery","url":"https://h/a.mp4","video":{"resolution":"1280x720","framerate":25.0,
                 "bitrate":390267.0,"encoder":{"type":"H.264 / AVC"}},"audio":{"bitrate":63607.0,"samplingrate":44100.0,
                 "encoder":{"type":"AAC (Advanced Audio Coding)"}}},
                {"type":"presenter/delivery","url":"https://h/b.flv","audio":{"encoder":{"type":"MP3 (MPEG audio layer 3)"}}},
                {"type":"presentation/delivery","transport":"HLS","url":"https://h/c.m3u8"},
                {"type":"presentation/delivery","transport":"RTMP","url":"rtmp://h/app/mp4:x"}]},
            "attachments":{"attachment":[{"mimetype":"text/xml","url":"https://h/x.xml"},{"mimetype":"image/jpeg","url":"https://h/p.jpg"}]}});
        let m = media(&mp, "https://p").unwrap();
        assert_eq!(m.formats.len(), 3);
        assert_eq!(m.formats[0].format_id, "presenter-720p");
        assert_eq!((m.formats[0].vcodec.as_deref(), m.formats[0].acodec.as_deref()), (Some("avc1"), Some("mp4a.40.2")));
        assert!(m.formats[1].is_audio_only());
        assert_eq!(m.formats[2].format_id, "presentation-hls");
        assert_eq!(m.thumbnail.as_deref(), Some("https://h/p.jpg"));
        assert_eq!(m.duration, Some(717.76));
        assert_eq!(m.upload_date.as_deref(), Some("20210503"));
        let old = json!({"search-results":{"result":{"mediapackage":{"id":"y"}}}});
        assert_eq!(results(&old).len(), 1);
        assert_eq!(results(&json!({"result":[{"mediapackage":{}},{}]})).len(), 2);
    }
}
