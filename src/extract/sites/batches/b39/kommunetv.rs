//! KommuneTV, Norwegian council meeting archives (yt-dlp's Kommunetv): `<municipality>.kommunetv.no/archive/<id>`.
//! The archive API (`/api/streams?streamType=1&id=<id>`) gives the meeting's title and its playlist; the first
//! item's link, its bookmark query (`wowzaplaystart`/`wowzaplayduration`) dropped, is the whole meeting as HLS.

use super::common::rx;
use crate::extract::util::jstr;
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

fn parse(url: &str) -> Option<(String, String)> {
    let c = rx(r"^https?://(\w+)\.kommunetv\.no/archive/(\w+)").captures(url)?;
    Some((c[1].to_string(), c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    parse(url).is_some()
}

/// The whole meeting's HLS link: the first playlist item's file without its query and fragment.
fn stream_link(data: &Value) -> Option<String> {
    let file = data["playlist"][0]["playlist"][0]["file"].as_str()?;
    Some(file.split(['?', '#']).next().unwrap_or(file).to_string()).filter(|u| u.starts_with("http"))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (town, id) = parse(url).ok_or_else(|| ExtractError::unsupported(url))?;
    // yt-dlp always asks oslo's API; each municipality's own host answers the same API for its archive.
    let api = |host: &str| format!("https://{host}.kommunetv.no/api/streams?streamType=1&id={id}");
    let data = match http.get_json(&api(&town), &[("Accept", "application/json")]).await {
        Ok(d) => d,
        Err(_) if town != "oslo" => http.get_json(&api("oslo"), &[("Accept", "application/json")]).await?,
        Err(e) => return Err(e),
    };
    let m3u8 = stream_link(&data).ok_or_else(|| ExtractError::unavailable("KommuneTV: this archive item has no video"))?;
    Ok(Extracted::Video(Media {
        title: jstr(&data, &["stream", "title"]).unwrap_or_else(|| format!("KommuneTV {id}")),
        id,
        extractor: "Kommunetv".into(),
        webpage_url: url.into(),
        duration: data["playlist"][0]["duration"].as_f64(),
        formats: vec![Format::hls("hls", &m3u8)],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls_and_stream() {
        assert_eq!(parse("https://oslo.kommunetv.no/archive/921"), Some(("oslo".into(), "921".into())));
        assert!(!matches("https://oslo.kommunetv.no/live"));
        let d = json!({"stream": {"title": "Bystyremøte"}, "playlist": [{"duration": 26056.0, "playlist": [
            {"file": "https://wms1.aventia.no/arkivF/_definst_/oslo/913828/921_36.smil/playlist.m3u8?wowzaplaystart=824000&wowzaplayduration=231000"}]}]});
        assert_eq!(stream_link(&d).as_deref(), Some("https://wms1.aventia.no/arkivF/_definst_/oslo/913828/921_36.smil/playlist.m3u8"));
    }
}
