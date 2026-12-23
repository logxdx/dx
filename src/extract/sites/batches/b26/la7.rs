//! LA7 Play (Italy): a programme, episode or clip page on `la7play.it` (any path). The site's persisted GraphQL
//! queries (`/api/gql/<query id>/<base64 JSON>`) give the page's entity type, then the video's data: the DASH and HLS
//! of its remote files on LA7's packager, plain MP4 links for older videos, and subtitles. Live channels are
//! DRM-protected.

use super::common::{base64_urlsafe, captures, media};
use crate::extract::util::{date_from_unix, jnum, jstr};
use crate::extract::{ExtractError, Extracted, Format, Http, Result, Subtitle};
use serde_json::{json, Value};

const VALID: &str = r"^https?://(?:www\.)?la7play\.it(/(?:[^/?#]+/)*([^/?#]+))";
const HOST: &str = "https://awsvodpkg.iltrovatore.it";

pub fn matches(url: &str) -> bool {
    captures(VALID, url).is_some()
}

async fn call(http: &Http, query: &str, path: &str) -> Result<Value> {
    let payload = base64_urlsafe(json!({"path": path}).to_string().as_bytes());
    let d = http.get_json(&format!("https://www.la7play.it/api/gql/{query}/{payload}"), &[]).await?;
    Ok(d["data"]["route"].clone())
}

/// The DASH, HLS and (older videos) MP4 formats for the video's remote files.
fn formats(upload: &Value) -> Option<Vec<Format>> {
    let path = jstr(upload, &["cf_remote_url"])?.replace(".mp4", "");
    let mut out = vec![
        Format::dash("dash", &format!("{HOST}/local/dash/,{path},.mp4.urlset/manifest.mpd")),
        Format::hls("hls", &format!("{HOST}/local/hls/,{path},.mp4.urlset/master.m3u8")),
    ];
    if jstr(upload, &["cf_old_entry_id"]).is_some() {
        for (i, q) in path.split(',').filter(|q| !q.is_empty()).enumerate() {
            let q = q.strip_prefix("//").map(|r| format!("/{r}")).unwrap_or_else(|| q.to_string());
            let mut f = Format::http(&format!("https-{i}"), &format!("{HOST}{q}.mp4"), "mp4");
            f.preference = Some(-1);
            out.push(f);
        }
    }
    Some(out)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let c = captures(VALID, url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (path, id) = (c[1].clone().unwrap_or_default(), c[2].clone().unwrap_or_default());
    let info = call(http, "cf87a75d078158e9", &path).await?;
    let kind = jstr(&info, &["entity", "__typename"]);
    let query = match kind.as_deref() {
        Some("NodeVideo") => "9e6877beb0b950cb",
        Some("NodeReplica") => "a9448166e3cd0b3d",
        Some("NodeEventoSingolo") => "150c651a74b13c6d",
        Some("NodeLiveStreaming") => return Err(ExtractError::drm("LA7")),
        Some("NodePaginaHub" | "NodeGuidaTv" | "NodeAggregatoreTassonomie") | None => {
            return Err(ExtractError::unavailable("LA7: there is no video at this link"))
        }
        Some(other) => return Err(ExtractError::parse(format!("LA7: unsupported page type {other}"))),
    };
    let data = call(http, query, &jstr(&info, &["entity", "path"]).unwrap_or(path)).await?;
    let e = &data["entity"];
    let upload = &e["uploadVideo"];
    let formats = formats(upload).ok_or_else(|| ExtractError::unavailable("LA7: this video has no stream"))?;
    let mut m = media(&id, &jstr(e, &["title"]).unwrap_or_else(|| id.clone()), "la7play.it", url, formats);
    m.description = jstr(e, &["body", "plainValue"]);
    m.duration = jnum(upload, &["cf_duration"]);
    m.timestamp = jnum(e, &["created", "timestamp"]).map(|t| t as i64);
    m.upload_date = m.timestamp.map(date_from_unix);
    m.thumbnail = jstr(upload, &["cf_thumbnail_url"]);
    m.channel = jstr(e, &["property", "titolo"]);
    for s in upload["subtitles"].as_array().into_iter().flatten() {
        let (Some(lang), Some(u)) = (jstr(s, &["lang"]), jstr(s, &["url"]).filter(|u| u.starts_with("http"))) else { continue };
        let ext = if u.contains(".srt") { "srt" } else { "vtt" };
        m.subtitles.entry(lang).or_default().push(Subtitle { url: u, ext: ext.into(), name: None });
    }
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_formats() {
        let c = captures(VALID, "https://www.la7play.it/in-onda/puntate/puntata-del-1-11-2026-398431").unwrap();
        assert_eq!((c[1].as_deref(), c[2].as_deref()), (Some("/in-onda/puntate/puntata-del-1-11-2026-398431"), Some("puntata-del-1-11-2026-398431")));
        assert!(matches("https://www.la7play.it/dream-bike-20-09-2026-393369"));
        assert!(!matches("https://www.la7play.it/"));
        let up: Value = serde_json::from_str(r#"{"cf_remote_url":"//content/entry/data/0/701/a_1.mp4,/content/entry/data/0/701/b_1.mp4","cf_old_entry_id":"0_x"}"#).unwrap();
        let f = formats(&up).unwrap();
        assert_eq!(f[0].url, "https://awsvodpkg.iltrovatore.it/local/dash/,//content/entry/data/0/701/a_1,/content/entry/data/0/701/b_1,.mp4.urlset/manifest.mpd");
        assert_eq!(f[2].url, "https://awsvodpkg.iltrovatore.it/content/entry/data/0/701/a_1.mp4");
        assert_eq!(f.len(), 4);
    }
}
