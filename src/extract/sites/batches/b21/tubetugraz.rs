//! TU Graz lecture recordings (Opencast): an episode (`tube.tugraz.at/paella/ui/watch.html?id=<uuid>`,
//! `tube.tugraz.at/portal/watch/<uuid>`) and a series (`tube.tugraz.at/paella/ui/browse.html?series=<uuid>`).
//! Many recordings are for TU Graz members only: those need `--cookies` from a signed-in browser.

use crate::extract::util::{jnum, jpath, jstr, query_param};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;

const API_EPISODE: &str = "https://tube.tugraz.at/search/episode.json";
const TYPES: [&str; 2] = ["presentation", "presenter"];

#[derive(Debug, PartialEq)]
enum Kind {
    Episode(String),
    Series(String),
}

fn is_uuid(s: &str) -> bool {
    crate::extract::util::regex_cached(r"^[0-9a-fA-F]{8}-(?:[0-9a-fA-F]{4}-){3}[0-9a-fA-F]{12}$").map(|r| r.is_match(s)).unwrap_or(false)
}

fn kind(url: &str) -> Option<Kind> {
    let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"))?.strip_prefix("tube.tugraz.at/")?;
    if rest.starts_with("paella/ui/watch.html?") {
        return query_param(url, "id").filter(|i| is_uuid(i)).map(Kind::Episode);
    }
    if let Some(id) = rest.strip_prefix("portal/watch/") {
        let id: String = id.chars().take(36).collect();
        return is_uuid(&id).then_some(Kind::Episode(id));
    }
    if let Some(q) = rest.strip_prefix("paella/ui/browse.html?series=") {
        let id: String = q.chars().take(36).collect();
        return is_uuid(&id).then_some(Kind::Series(id));
    }
    None
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// One value or the first of a list.
fn one(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::Array(a) => a.first().and_then(|x| x.as_str()).map(str::to_string),
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        _ => None,
    }
}

fn set_type(mut f: Format, t: &str) -> Format {
    f.format_note = Some(t.to_string());
    if !t.starts_with(TYPES[0]) {
        f.preference = Some(-2);
    }
    f
}

/// Formats of an episode's tracks; (formats, has an HLS track, has a DASH track).
fn track_formats(tracks: &Value) -> (Vec<Format>, bool, bool) {
    let list: Vec<Value> = match tracks {
        Value::Array(a) => a.clone(),
        Value::Object(_) => vec![tracks.clone()],
        _ => Vec::new(),
    };
    let (mut has_hls, mut has_dash) = (false, false);
    let mut out = Vec::new();
    for t in &list {
        let Some(u) = jstr(t, &["tags", "url"]).or_else(|| jstr(t, &["url"])) else { continue };
        let ty = jstr(t, &["type"]).unwrap_or_else(|| "unknown".into());
        let transport = jstr(t, &["transport"]).unwrap_or_else(|| "https".into()).to_ascii_lowercase();
        let f = match transport.as_str() {
            "https" => {
                let ext = crate::extract::util::url_ext(&u).unwrap_or_else(|| "mp4".into());
                let mut f = Format::http(&format!("https-{}", ty.replace('/', "-")), &u, &ext);
                f.abr = jnum(t, &["audio", "bitrate"]).map(|b| b / 1000.0);
                f.fps = jnum(t, &["video", "framerate"]);
                if let Some((w, h)) = jstr(t, &["video", "resolution"]).and_then(|r| {
                    let (w, h) = r.split_once('x')?;
                    Some((w.parse().ok()?, h.parse().ok()?))
                }) {
                    f.width = Some(w);
                    f.height = Some(h);
                }
                let vbr = jnum(t, &["video", "bitrate"]).map(|b| b / 1000.0);
                f.tbr = match (vbr, f.abr) {
                    (Some(v), Some(a)) => Some(v + a),
                    (v, a) => v.or(a),
                };
                if t.get("video").is_none() && t.get("audio").is_some() {
                    f = f.audio_only("mp4a.40.2");
                }
                f
            }
            "hls" => {
                has_hls = true;
                Format::hls(&format!("hls-{}", ty.replace('/', "-")), &u)
            }
            "dash" => {
                has_dash = true;
                Format::dash(&format!("dash-{}", ty.replace('/', "-")), &u)
            }
            _ => continue,
        };
        out.push(set_type(f, &ty));
    }
    (out, has_hls, has_dash)
}

async fn episode(http: &Http, info: &Value, webpage: &str) -> Result<Media> {
    let id = jstr(info, &["id"]).unwrap_or_default();
    let (mut formats, has_hls, has_dash) = track_formats(jpath(info, &["mediapackage", "media", "track"]).unwrap_or(&Value::Null));
    for t in TYPES {
        if !has_hls {
            let u = format!("https://wowza.tugraz.at/matterhorn_engage/smil:engage-player_{id}_{t}.smil/playlist.m3u8");
            if http.probe(&u, &[]).await.is_ok() {
                formats.push(set_type(Format::hls(&format!("hls-{t}"), &u), t));
            }
        }
        if !has_dash {
            let u = format!("https://wowza.tugraz.at/matterhorn_engage/smil:engage-player_{id}_{t}.smil/manifest_mpm4sav_mvlist.mpd");
            if http.probe(&u, &[]).await.is_ok() {
                formats.push(set_type(Format::dash(&format!("dash-{t}"), &u), t));
            }
        }
    }
    super::common::unique_ids(&mut formats);
    if formats.is_empty() {
        return Err(ExtractError::login("TU Graz: no recording here; members-only lectures need --cookies from a signed-in browser"));
    }
    let title = jstr(info, &["mediapackage", "title"]).or_else(|| jstr(info, &["dcTitle"])).unwrap_or_else(|| format!("TubeTuGraz video #{id}"));
    let creators: Vec<String> = match jpath(info, &["mediapackage", "creators", "creator"]).or_else(|| info.get("dcCreator")) {
        Some(Value::Array(a)) => a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect(),
        Some(Value::String(s)) if !s.is_empty() => vec![s.clone()],
        _ => Vec::new(),
    };
    Ok(Media {
        id: id.clone(),
        title,
        extractor: "TubeTuGraz".into(),
        webpage_url: webpage.into(),
        uploader: (!creators.is_empty()).then(|| creators.join(", ")),
        channel: jstr(info, &["mediapackage", "seriestitle"]),
        channel_id: jstr(info, &["mediapackage", "series"]).or_else(|| one(info.get("dcIsPartOf"))),
        formats,
        ..Default::default()
    })
}

fn results(d: &Value) -> Vec<Value> {
    match &d["search-results"]["result"] {
        Value::Array(a) => a.clone(),
        v @ Value::Object(_) => vec![v.clone()],
        _ => Vec::new(),
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Episode(id) => {
            let d = http.get_json(&format!("{API_EPISODE}?id={id}&limit=1"), &[]).await?;
            let info = results(&d).into_iter().next().unwrap_or_else(|| serde_json::json!({"id": id}));
            Ok(Extracted::Video(episode(http, &info, url).await?))
        }
        Kind::Series(id) => {
            let d = http.get_json(&format!("{API_EPISODE}?sid={id}"), &[]).await?;
            let title = match http.get_json(&format!("https://tube.tugraz.at/series/series.json?seriesId={id}&count=1&sort=TITLE"), &[]).await {
                Ok(s) => jstr(&s, &["catalogs", "0", "http://purl.org/dc/terms/", "title", "0", "value"]),
                Err(_) => None,
            };
            let entries = results(&d)
                .iter()
                .filter_map(|e| {
                    let eid = jstr(e, &["id"])?;
                    Some(Entry {
                        url: format!("https://tube.tugraz.at/paella/ui/watch.html?id={eid}"),
                        id: Some(eid),
                        title: jstr(e, &["mediapackage", "title"]).or_else(|| jstr(e, &["dcTitle"])),
                        ..Default::default()
                    })
                })
                .collect();
            Ok(Extracted::Playlist(Playlist {
                title: title.unwrap_or_else(|| id.clone()),
                id,
                extractor: "TubeTuGrazSeries".into(),
                webpage_url: url.into(),
                entries,
                ..Default::default()
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(
            kind("https://tube.tugraz.at/paella/ui/watch.html?id=f2634392-e40e-4ac7-9ddc-47764aa23d40"),
            Some(Kind::Episode("f2634392-e40e-4ac7-9ddc-47764aa23d40".into()))
        );
        assert_eq!(
            kind("https://tube.tugraz.at/portal/watch/ab28ec60-8cbe-4f1a-9b96-a95add56c612"),
            Some(Kind::Episode("ab28ec60-8cbe-4f1a-9b96-a95add56c612".into()))
        );
        assert_eq!(
            kind("https://tube.tugraz.at/paella/ui/browse.html?series=0e6351b7-c372-491e-8a49-2c9b7e21c5a6"),
            Some(Kind::Series("0e6351b7-c372-491e-8a49-2c9b7e21c5a6".into()))
        );
        assert!(!matches("https://tube.tugraz.at/paella/ui/watch.html?id=nope"));
    }

    #[test]
    fn tracks() {
        let t = serde_json::json!([
            {"type": "presenter/delivery", "transport": "HTTPS", "url": "https://a/b.mp4", "video": {"resolution": "1280x720", "bitrate": 1000000}, "audio": {"bitrate": 128000}},
            {"type": "presentation/delivery", "transport": "HLS", "tags": {"url": "https://a/c.m3u8"}},
            {"type": "x", "transport": "RTMP", "url": "rtmp://a"}
        ]);
        let (f, hls, dash) = track_formats(&t);
        assert_eq!(f.len(), 2);
        assert!(hls && !dash);
        assert_eq!(f[0].height, Some(720));
        assert_eq!(f[0].preference, Some(-2));
        assert_eq!(f[1].preference, None);
    }
}
