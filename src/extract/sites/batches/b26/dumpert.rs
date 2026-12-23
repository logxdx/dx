//! Dumpert (Dutch funny videos): an item (`dumpert.nl/item/<id>_<hash>`, `/embed/...`, `legacy.dumpert.nl/mediabase/
//! <id>/<hash>`, any page with `?selectedId=<id>_<hash>`) through the mobile API: its MP4 renditions and HLS.

use super::common::{captures, media};
use crate::extract::util::{date_from_unix, jnum, jstr, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Result, Thumbnail};

const VALID: &str =
    r"^https?://(?:(?:www|legacy)\.)?dumpert\.nl/(?:(?:mediabase|embed|item)/|[^#]*[?&]selectedId=)([0-9]+[/_][0-9a-zA-Z]+)";

pub fn matches(url: &str) -> bool {
    captures(VALID, url).is_some()
}

fn quality(version: &str) -> i32 {
    ["flv", "mobile", "tablet", "720p", "1080p"].iter().position(|q| *q == version).map(|p| p as i32).unwrap_or(-1)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let raw = captures(VALID, url).and_then(|c| c[1].clone()).ok_or_else(|| ExtractError::unsupported(url))?;
    let key = raw.replace('/', "_");
    let id = raw.replace('_', "/");
    let d = http.get_json(&format!("https://api-live.dumpert.nl/mobile_api/json/info/{key}"), &[]).await?;
    let item = d["items"].as_array().and_then(|a| a.first()).ok_or_else(|| ExtractError::unavailable("Dumpert: no such item"))?;
    let title = jstr(item, &["title"]).ok_or_else(|| ExtractError::unavailable("Dumpert: no such item"))?;
    let med = item["media"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|m| jstr(m, &["mediatype"]).as_deref() == Some("VIDEO"))
        .ok_or_else(|| ExtractError::unavailable("Dumpert: this item is not a video"))?;
    let mut formats = Vec::new();
    for v in med["variants"].as_array().into_iter().flatten() {
        let Some(uri) = jstr(v, &["uri"]) else { continue };
        let version = jstr(v, &["version"]).unwrap_or_else(|| "mp4".into());
        let mut f = if uri.contains(".m3u8") { Format::hls(&version, &uri) } else { Format::http(&version, &uri, "mp4") };
        f.preference = Some(quality(&version));
        formats.push(f);
    }
    let mut thumbnails = Vec::new();
    for t in ["thumb", "still"] {
        for s in ["", "-medium", "-large"] {
            if let Some(u) = jstr(item, &["stills", &format!("{t}{s}")]) {
                thumbnails.push(Thumbnail { url: u, width: None, height: None });
            }
        }
    }
    let ts = jstr(item, &["published_at"]).and_then(|s| unix_from_iso(&s));
    let mut m = media(&id, &title, "Dumpert", url, formats);
    m.description = jstr(item, &["description"]);
    m.duration = jnum(med, &["duration"]);
    m.thumbnail = jstr(item, &["thumbnail"]).or_else(|| thumbnails.last().map(|t| t.url.clone()));
    m.thumbnails = thumbnails;
    m.timestamp = ts;
    m.upload_date = ts.map(date_from_unix);
    m.tags = jstr(item, &["tags"]).map(|t| t.split_whitespace().map(str::to_string).collect()).unwrap_or_default();
    m.age_limit = item["nsfw"].as_bool().map(|n| if n { 18 } else { 0 });
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        let id = |u: &str| captures(VALID, u).and_then(|c| c[1].clone());
        assert_eq!(id("https://www.dumpert.nl/item/6646981_951bc60f").as_deref(), Some("6646981_951bc60f"));
        assert_eq!(id("http://legacy.dumpert.nl/mediabase/6646981/951bc60f").as_deref(), Some("6646981/951bc60f"));
        assert_eq!(id("http://legacy.dumpert.nl/embed/6675421/dc440fe7").as_deref(), Some("6675421/dc440fe7"));
        assert_eq!(id("https://www.dumpert.nl/toppers/dag?selectedId=100086074_f5cef3ac").as_deref(), Some("100086074_f5cef3ac"));
        assert_eq!(id("https://www.dumpert.nl/?selectedId=100031688_b317a185").as_deref(), Some("100031688_b317a185"));
        assert!(!matches("https://www.dumpert.nl/toppers"));
        assert!(quality("1080p") > quality("mobile"));
    }
}
