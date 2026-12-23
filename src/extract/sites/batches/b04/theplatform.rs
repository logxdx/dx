//! The parts of ThePlatform (mpx, `link.theplatform.com`) that NBCUniversal's sites use: the SMIL answer of a release
//! (its media links, or the exception that says why there are none) and the `format=preview` metadata. Batch 12's
//! ThePlatform, A+E Networks and HGTV extractors build on it too (`batches/b12/theplatform.rs`).

use crate::extract::util::{jnum, jstr};
use crate::extract::{Chapter, ExtractError, Format, Http, Result, Subtitle, Thumbnail};
use serde_json::Value;
use std::collections::BTreeMap;

/// One `<video>` of a SMIL answer.
#[derive(Debug, Clone, PartialEq)]
pub struct SmilVideo {
    pub src: String,
    pub mime: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// Milliseconds.
    pub dur_ms: Option<f64>,
    /// `system-bitrate`, kbit/s.
    pub tbr: Option<f64>,
}

/// A SMIL answer: its videos, caption streams, or the exception ThePlatform gave instead.
#[derive(Debug, Default)]
pub struct Smil {
    pub videos: Vec<SmilVideo>,
    pub subtitles: Vec<(String, String)>,
    /// (`exception` param, `abstract` text) of an error answer.
    pub exception: Option<(String, String)>,
}

pub fn parse_smil(xml: &str) -> Result<Smil> {
    let doc = roxmltree::Document::parse(xml).map_err(|e| ExtractError::parse(format!("ThePlatform: bad SMIL ({e})")))?;
    let mut out = Smil::default();
    for n in doc.descendants().filter(|n| n.is_element()) {
        match n.tag_name().name() {
            "video" => {
                let Some(src) = n.attribute("src").filter(|s| s.starts_with("http")) else { continue };
                out.videos.push(SmilVideo {
                    src: src.to_string(),
                    mime: n.attribute("type").map(str::to_string),
                    width: n.attribute("width").and_then(|w| w.parse().ok()),
                    height: n.attribute("height").and_then(|h| h.parse().ok()),
                    dur_ms: n.attribute("dur").and_then(|d| d.trim_end_matches("ms").parse().ok()),
                    tbr: n.attribute("system-bitrate").and_then(|b| b.parse::<f64>().ok()).filter(|b| *b > 0.0).map(|b| b / 1000.0),
                });
            }
            "textstream" => {
                if let Some(src) = n.attribute("src").filter(|s| s.starts_with("http")) {
                    out.subtitles.push((n.attribute("lang").unwrap_or("en").to_string(), src.to_string()));
                }
            }
            "ref" => {
                let exc = n
                    .children()
                    .find(|c| c.tag_name().name() == "param" && c.attribute("name") == Some("exception"))
                    .and_then(|c| c.attribute("value"));
                if let Some(e) = exc {
                    out.exception = Some((e.to_string(), n.attribute("abstract").unwrap_or("").to_string()));
                }
            }
            _ => {}
        }
    }
    Ok(out)
}

/// The error a SMIL exception stands for.
pub fn exception_error(site: &str, exc: &str, text: &str) -> ExtractError {
    match exc {
        "GeoLocationBlocked" => ExtractError::new("GEO_BLOCKED", format!("{site}: {}", if text.is_empty() { "this video is not available in your location" } else { text })),
        "Expired" | "NotYetAvailable" => ExtractError::unavailable(format!("{site}: {text}")),
        "InvalidAuthToken" | "MissingAuthToken" | "AuthRequired" | "ConcurrencyLimitViolation" => {
            ExtractError::login(format!("{site}: this video needs a TV provider sign-in, which dx doesn't do"))
        }
        _ => ExtractError::unavailable(format!("{site}: {}", if text.is_empty() { exc } else { text })),
    }
}

/// The SMIL answer of `link.theplatform.com/s/<path>` with `query` (without `format`).
pub async fn smil(http: &Http, path: &str, query: &str) -> Result<Smil> {
    let sep = if query.is_empty() { "" } else { "&" };
    smil_at(http, &format!("https://link.theplatform.com/s/{path}?{query}{sep}format=SMIL")).await
}

/// The SMIL answer of a full release link (which already carries `format=SMIL`).
pub async fn smil_at(http: &Http, url: &str) -> Result<Smil> {
    // An error answer (geo block, expired release) may come with a 4xx status and still explain itself in SMIL.
    let r = http
        .client()
        .get(url)
        .header("User-Agent", &http.user_agent)
        .send()
        .await
        .map_err(|e| ExtractError::new("NETWORK", format!("ThePlatform: {e}")))?;
    let status = r.status().as_u16();
    let xml = r.text().await.map_err(|e| ExtractError::new("NETWORK", e.to_string()))?;
    match parse_smil(&xml) {
        Ok(s) => Ok(s),
        Err(_) if status == 404 || status == 410 => Err(ExtractError::unavailable("ThePlatform: this video is no longer available")),
        Err(_) if status >= 400 => Err(ExtractError::new("HTTP_STATUS", format!("ThePlatform answered {status}"))),
        Err(e) => Err(e),
    }
}

/// The `format=preview` metadata of a release (empty when it can't be read).
pub async fn preview(http: &Http, path: &str) -> Value {
    http.get_json(&format!("https://link.theplatform.com/s/{path}?format=preview"), &[]).await.unwrap_or(Value::Null)
}

fn caption_ext(mime: &str) -> &'static str {
    match mime {
        "text/vtt" => "vtt",
        "text/srt" => "srt",
        "text/scc" => "scc",
        m if m.contains("smptett") || m.contains("ttml") || m.contains("dfxp") => "ttml",
        _ => "ttml",
    }
}

/// What the preview metadata says: (title, description, duration s, timestamp s, uploader, tags, captions, thumbnail).
pub struct Preview {
    pub title: Option<String>,
    pub description: Option<String>,
    pub duration: Option<f64>,
    pub timestamp: Option<i64>,
    pub uploader: Option<String>,
    pub tags: Vec<String>,
    pub subtitles: BTreeMap<String, Vec<Subtitle>>,
    pub thumbnails: Vec<Thumbnail>,
    pub chapters: Vec<Chapter>,
    pub age_limit: Option<u32>,
}

/// The age a TV or film rating (`TV-14`, `PG-13`, `R`) stands for (yt-dlp's `parse_age_limit`).
pub fn age_from_rating(r: &str) -> Option<u32> {
    let r = r.trim().to_ascii_uppercase();
    Some(match r.as_str() {
        "G" | "TV-Y" | "TV-G" | "TV-PG" => 0,
        "TV-Y7" | "TV-Y7-FV" => 7,
        "PG" => 10,
        "PG-13" => 13,
        "TV-14" => 14,
        "R" => 16,
        "TV-MA" => 17,
        "NC" | "NC-17" => 18,
        _ => return r.trim_end_matches('+').parse().ok().filter(|a: &u32| *a <= 21),
    })
}

pub fn parse_preview(v: &Value) -> Preview {
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for c in v["captions"].as_array().into_iter().flatten() {
        let Some(src) = jstr(c, &["src"]).filter(|s| s.starts_with("http")) else { continue };
        let lang = jstr(c, &["lang"]).filter(|l| !l.is_empty() && l != "un").unwrap_or_else(|| "en".into());
        subtitles.entry(lang).or_default().push(Subtitle { url: src, ext: caption_ext(&jstr(c, &["type"]).unwrap_or_default()).into(), name: None });
    }
    let tags = jstr(v, &["keywords"])
        .map(|k| k.split([',', ';']).map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).collect())
        .unwrap_or_default();
    let mut chapters: Vec<Chapter> = v["chapters"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| {
            Some(Chapter {
                start_time: jnum(c, &["startTime"])? / 1000.0,
                end_time: jnum(c, &["endTime"]).map(|e| e / 1000.0).unwrap_or(0.0),
                title: String::new(),
            })
        })
        .collect();
    // A last chapter without an end runs to the end of the video; a single chapter spanning nothing is noise.
    let duration = jnum(v, &["duration"]).map(|d| d / 1000.0).filter(|d| *d > 0.0);
    if let (Some(last), Some(d)) = (chapters.last_mut(), duration) {
        if last.end_time <= last.start_time {
            last.end_time = d;
        }
    }
    chapters.retain(|c| c.end_time > c.start_time);
    if chapters.len() == 1 {
        chapters.clear();
    }
    let age_limit = v["ratings"].as_array().into_iter().flatten().find_map(|r| jstr(r, &["rating"]).and_then(|r| age_from_rating(&r)));
    Preview {
        chapters,
        age_limit,
        title: jstr(v, &["title"]),
        description: jstr(v, &["description"]).filter(|d| !d.is_empty()),
        duration: jnum(v, &["duration"]).map(|d| d / 1000.0).filter(|d| *d > 0.0),
        timestamp: jnum(v, &["pubDate"]).map(|t| (t / 1000.0) as i64).filter(|t| *t > 0),
        uploader: jstr(v, &["billingCode"]).filter(|s| !s.is_empty()),
        tags,
        subtitles,
        thumbnails: jstr(v, &["defaultThumbnailUrl"]).map(|url| vec![Thumbnail { url, width: None, height: None }]).unwrap_or_default(),
    }
}

/// Formats of a SMIL answer: HLS playlists and plain files.
pub fn smil_formats(s: &Smil) -> Vec<Format> {
    let mut out: Vec<Format> = Vec::new();
    for v in &s.videos {
        if out.iter().any(|f| f.url == v.src) {
            continue;
        }
        let is_hls = v.src.contains(".m3u8") || v.mime.as_deref().is_some_and(|m| m.contains("mpegurl") || m.contains("mpegURL"));
        if is_hls {
            out.push(Format::hls("hls", &v.src));
        } else if v.src.contains(".mpd") {
            out.push(Format::dash("dash", &v.src));
        } else {
            let ext = crate::extract::util::url_ext(&v.src).unwrap_or_else(|| "mp4".into());
            let mut f = Format::http(&format!("https-{}", v.height.map(|h| format!("{h}p")).unwrap_or(ext.clone())), &v.src, &ext);
            f.width = v.width;
            f.height = v.height;
            f.tbr = v.tbr;
            out.push(f);
        }
    }
    out
}

/// NBCUniversal's HLS link for release `path` (with `query`, e.g. an auth token): what `formats=m3u+none,mpeg4` gives,
/// or, when that is a DRM'd CMAF master, the clear HLS that `formats=mpeg4` gives a template for. DRM-only media is
/// refused.
pub async fn nbcu_hls(http: &Http, site: &str, path: &str, query: &str) -> Result<(String, Smil)> {
    let base = format!("{query}{}manifest=m3u&switch=HLSServiceSecure", if query.is_empty() { "" } else { "&" });
    let first = smil(http, path, &format!("{base}&formats=m3u%2Bnone,mpeg4")).await?;
    let Some(orig) = first.videos.iter().map(|v| v.src.clone()).find(|s| s.contains(".m3u8")) else {
        return Err(match &first.exception {
            Some((e, t)) => exception_error(site, e, t),
            None => ExtractError::unavailable(format!("{site}: no stream for this video")),
        });
    };
    let mut url = orig.clone();
    if let Some(folders) = cmaf_folders(&orig) {
        let second = smil(http, path, &format!("{base}&formats=mpeg4")).await?;
        if let Some(t) = second.videos.iter().map(|v| v.src.clone()).find(|s| s.contains(".m3u8")) {
            url = t.replace("{folders}", &folders);
        }
    }
    if url.contains("/mpeg_cenc") || url.contains("/mpeg_cbcs") {
        return Err(ExtractError::drm(site));
    }
    // NBCUniversal's CDNs refuse the playlist (403) outside the US even when mpx itself didn't.
    if let Ok(r) = http.client().get(&url).header("User-Agent", &http.user_agent).send().await {
        if r.status().as_u16() == 403 {
            return Err(ExtractError::new("GEO_BLOCKED", format!("{site}: this video plays only in the US")));
        }
    }
    Ok((url, first))
}

/// The `{folders}` part of a DRM'd CMAF master link (`https://<host>/prod/<x>/<folders>/cmaf/mpeg_cbcs.../master_cmaf....m3u8`).
fn cmaf_folders(url: &str) -> Option<String> {
    use regex::Regex;
    use std::sync::OnceLock;
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^https?://[^/?#]+/prod/[\w-]+/([^?#]+/)cmaf/mpeg_(?:cbcs|cenc)\w*/master_cmaf\w*\.m3u8").unwrap());
    re.captures(url).map(|c| c[1].to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smil_answers() {
        let ok = r#"<smil xmlns="http://www.w3.org/2005/SMIL21/Language"><body><seq><par><switch>
            <video src="https://vod/prod/nbc/bd3/Ywo/2848237/x/cmaf/mpeg_2sec/master_cmaf.m3u8" system-bitrate="0" height="1080" width="1920"/>
            <ref src="https://vod/a.m3u8" title="T" dur="236665ms"><param name="airDate" value="1424246400000"/></ref>
            </switch><textstream src="https://a/c.vtt" lang="en"/></par></seq></body></smil>"#;
        let s = parse_smil(ok).unwrap();
        assert_eq!(s.videos.len(), 1);
        assert_eq!(s.videos[0].height, Some(1080));
        assert!(s.exception.is_none());
        assert_eq!(smil_formats(&s)[0].format_id, "hls");
        let geo = r#"<smil xmlns="http://www.w3.org/2005/SMIL21/Language"><body><seq>
            <ref src="http://link.theplatform.com/s/errorFiles/Unavailable.flv" title="Geographic Restriction" abstract="This content is not available in your location.">
            <param name="isException" value="true"/><param name="exception" value="GeoLocationBlocked"/></ref></seq></body></smil>"#;
        let s = parse_smil(geo).unwrap();
        let (e, t) = s.exception.unwrap();
        assert_eq!(exception_error("NBC", &e, &t).code, "GEO_BLOCKED");
        assert_eq!(
            cmaf_folders("https://vod-lf-oneapp-prd.akamaized.net/prod/nbc/a/b/123/cmaf/mpeg_cbcs/master_cmaf.m3u8").as_deref(),
            Some("a/b/123/")
        );
        assert_eq!(cmaf_folders("https://vod/prod/nbc/a/cmaf/mpeg_2sec/master_cmaf.m3u8"), None);
    }

    #[test]
    fn preview_metadata() {
        let v = serde_json::json!({"title": "Keyed Up", "duration": 169000, "pubDate": 1533711618000i64, "billingCode": "NBCU-MPAT",
            "keywords": "a, b;c", "defaultThumbnailUrl": "https://a/t.jpg",
            "captions": [{"type": "application/smptett+xml", "lang": "un", "src": "https://a/c.tt"}, {"type": "text/vtt", "lang": "es", "src": "https://a/c.vtt"}]});
        let p = parse_preview(&v);
        assert_eq!((p.duration, p.timestamp, p.uploader.as_deref()), (Some(169.0), Some(1533711618), Some("NBCU-MPAT")));
        assert_eq!(p.tags, vec!["a", "b", "c"]);
        assert_eq!(p.subtitles["en"][0].ext, "ttml");
        assert_eq!(p.subtitles["es"][0].ext, "vtt");
    }
}
