//! Piksel's video player (`player.piksel.tech/v/<id>`, `player.piksel.com/v/refid/<ref>/prefid/<id>`, and the white-label
//! hosts yt-dlp lists): the player page's app token, then the program API's asset files (MP4s), its HLS links and its
//! captions. (yt-dlp also reads the asset's SMIL; dx uses the files and HLS, which every asset has.)

use super::common::search;
use crate::extract::util::{html_unescape, jnum, jstr, unix_from_iso, date_from_unix, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle};
use serde_json::Value;

/// (ref id, id).
fn parts(url: &str) -> Option<(Option<String>, String)> {
    let re = crate::extract::util::regex_cached(
        r"^https?://(?:(?:player\.(?:olympusattelecom|vibebyvista)|(?:api|player)\.multicastmedia|(?:api-ovp|player)\.piksel)\.(?:com|tech)|(?:mz-edge\.stream\.co|movie-s\.nhk\.or)\.jp|vidego\.baltimorecity\.gov)/v/(?:refid/([^/]+)/prefid/)?([\w-]+)",
    )
    .ok()?;
    let c = re.captures(url)?;
    Some((c.get(1).map(|m| m.as_str().to_string()), c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    parts(url).is_some()
}

/// A call to the player's web service; its `response`, or the failure reason.
async fn call(http: &Http, base: &str, token: &str, resource: &str, query: &str) -> Result<Value> {
    let origin = crate::extract::util::origin(base).unwrap_or_else(|| "https://player.piksel.tech".into());
    let u = format!("{origin}/ws/ws_{resource}/api/{token}/mode/json/apiv/5?{query}");
    let d = http.get_json(&u, &[]).await?;
    let r = d["response"].clone();
    if !r.is_object() {
        return Err(ExtractError::parse("Piksel: empty response from the API"));
    }
    if let Some(reason) = jstr(&r, &["failure", "reason"]) {
        return Err(ExtractError::unavailable(format!("Piksel: {reason}")));
    }
    Ok(r)
}

/// An asset file as a format; `asset_type` is `video` or `audio`.
fn file_format(f: &Value, asset_type: Option<&str>) -> Option<Format> {
    let u = html_unescape(&jstr(f, &["http_url"])?);
    let vbr = jnum(f, &["videoBitrate"]).map(|b| (b / 1024.0).round());
    let abr = jnum(f, &["audioBitrate"]).map(|b| (b / 1024.0).round());
    let tbr = match asset_type {
        Some("video") => Some(vbr.unwrap_or(0.0) + abr.unwrap_or(0.0)),
        Some("audio") => abr,
        _ => None,
    };
    let ext = url_ext(&u).unwrap_or_else(|| "mp4".into());
    let mut fmt = Format::http(&tbr.map(|t| format!("http-{t}")).unwrap_or_else(|| "http".into()), &u, &ext);
    fmt.tbr = tbr;
    fmt.abr = abr;
    fmt.width = jnum(f, &["videoWidth"]).map(|x| x as u32);
    fmt.height = jnum(f, &["videoHeight"]).map(|x| x as u32);
    fmt.filesize = jnum(f, &["filesize"]).map(|x| x as u64);
    if asset_type == Some("audio") {
        fmt = fmt.audio_only(&ext);
    }
    Some(fmt)
}

fn formats_of(asset: &Value) -> Vec<Format> {
    let asset_type = jstr(asset, &["assetType"]).or_else(|| jstr(asset, &["asset_type"]));
    let mut out: Vec<Format> = asset["assetFiles"].as_array().into_iter().flatten().filter_map(|f| file_format(f, asset_type.as_deref())).collect();
    if let Some(f) = file_format(&asset["referenceFile"], asset_type.as_deref()) {
        out.push(f);
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (ref_id, display) = parts(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http.get_text(url, &[]).await?;
    let token = search(&page, &[r#"clientAPI\s*:\s*"([^"]+)""#, r#"data-de-api-key\s*=\s*"([^"]+)""#]).ok_or_else(|| ExtractError::parse("Piksel: no app token on the player page"))?;
    let query = match &ref_id {
        Some(r) => format!("refid={r}&prefid={display}"),
        None => format!("v={display}"),
    };
    let r = call(http, url, &token, "program", &query).await?;
    let program = &r["WsProgramResponse"]["program"];
    let asset = &program["asset"];
    let id = jstr(program, &["uuid"]).unwrap_or(display);
    let mut formats = formats_of(asset);
    if formats.is_empty() {
        if let Some(aid) = jstr(asset, &["assetid"]).or_else(|| jstr(program, &["assetid"])) {
            if let Ok(fr) = call(http, url, &token, "asset_file", &format!("assetid={aid}")).await {
                let asset_type = jstr(asset, &["assetType"]).or_else(|| jstr(asset, &["asset_type"]));
                formats.extend(fr["WsAssetFileResponse"]["AssetFiles"].as_array().into_iter().flatten().filter_map(|f| file_format(f, asset_type.as_deref())));
            }
        }
    }
    if let Some(m3u8) = ["m3u8iPadURL", "ipadM3u8Url", "m3u8AndroidURL", "m3u8iPhoneURL", "iphoneM3u8Url"].iter().find_map(|k| jstr(asset, &[*k])) {
        formats.push(Format::hls("hls", &m3u8));
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Piksel: no playable files for this video"));
    }
    let mut subtitles = std::collections::BTreeMap::new();
    for c in asset["captions"].as_array().into_iter().flatten() {
        if let Some(u) = jstr(c, &["url"]) {
            let ext = url_ext(&u).unwrap_or_else(|| "vtt".into());
            subtitles.entry(jstr(c, &["locale"]).unwrap_or_else(|| "en".into())).or_insert_with(Vec::new).push(Subtitle { url: u, ext, name: jstr(c, &["title"]) });
        }
    }
    let ts = jstr(asset, &["dateadd"]).and_then(|t| unix_from_iso(&t));
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(asset, &["title"]).unwrap_or(id),
        extractor: "Piksel".into(),
        webpage_url: url.to_string(),
        description: asset["description"].as_str().map(str::to_string),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jnum(program, &["duration"]),
        thumbnail: jstr(program, &["posterUrl"]).or_else(|| jstr(program, &["thumbnailUrl"])),
        formats,
        subtitles,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls() {
        assert_eq!(parts("http://player.piksel.tech/v/ums2867l"), Some((None, "ums2867l".into())));
        assert_eq!(
            parts("http://player.piksel.com/v/refid/nhkworld/prefid/nw_vod_v_en_2019_240_20190823233000_02_1566873477"),
            Some((Some("nhkworld".into()), "nw_vod_v_en_2019_240_20190823233000_02_1566873477".into()))
        );
        assert!(matches("https://vidego.baltimorecity.gov/v/abc12"));
        assert!(!matches("https://piksel.com/v/abc"));
    }

    #[test]
    fn files() {
        let a = json!({"assetType": "video", "assetFiles": [{"http_url": "https://x/a.mp4?a=1&amp;b=2", "videoBitrate": 1024000, "audioBitrate": 131072, "videoWidth": 1280, "videoHeight": 720}],
            "referenceFile": {"http_url": null}});
        let f = formats_of(&a);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].url, "https://x/a.mp4?a=1&b=2");
        assert_eq!(f[0].tbr, Some(1128.0));
        assert_eq!(f[0].format_id, "http-1128");
    }
}
