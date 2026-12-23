//! Česká televize (`ceskatelevize.cz/porady/...`, `/ivysilani/...`, `/zive/<channel>/`): the page's Next.js data names
//! the programme's IDEC (or, live, the channel's encoder `CH_n`), and the player's playlist API
//! (`api.ceskatelevize.cz/video/v1/playlist-vod/v1/stream-data/media/external/<IDEC>`,
//! `.../playlist-live/v1/stream-data/channel/<CH_n>`) gives a signed HLS link. The `iframe-hash` and
//! `get-client-playlist` endpoints yt-dlp used are gone. Programmes limited to the Czech Republic answer GEO_BLOCKED,
//! DRM-only ones DRM_PROTECTED.

use crate::extract::util::{jnum, jstr, meta, path_parts, query_param};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

const VOD_API: &str = "https://api.ceskatelevize.cz/video/v1/playlist-vod/v1/stream-data/media/external";
const LIVE_API: &str = "https://api.ceskatelevize.cz/video/v1/playlist-live/v1/stream-data/channel";
const STREAM_QUERY: &str = "canPlayDrm=false&streamType=hls&quality=web&maxQualityCount=5";

pub fn matches(url: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^https?://(?:www\.)?ceskatelevize\.cz/(?:ivysilani|porady|zive)/(?:[^/?#&]+/)*[^/#?]+").unwrap()).is_match(url)
}

fn next_data(html: &str) -> Option<Value> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"(?s)<script[^>]+id="__NEXT_DATA__"[^>]*>(.+?)</script>"#).unwrap());
    serde_json::from_str(&re.captures(html)?[1]).ok()
}

/// What the page plays: a live channel encoder, or an IDEC.
#[derive(Debug, PartialEq)]
enum Source {
    Live(String),
    Idec(String),
    Bonus(String),
}

fn source(next: &Value, live_page: bool) -> Option<Source> {
    let data = &next["props"]["pageProps"]["data"];
    if live_page {
        let lb = &data["liveBroadcast"];
        return jstr(lb, &["current", "encoder"]).or_else(|| jstr(lb, &["id"])).map(Source::Live);
    }
    for path in [&["episode", "idec"][..], &["mediaMeta", "idec"], &["show", "idec"]] {
        if let Some(i) = jstr(data, path) {
            return Some(Source::Idec(i));
        }
    }
    if let Some(i) = jstr(&next["props"]["pageProps"]["extra"], &["idec"]) {
        return Some(Source::Idec(i));
    }
    jstr(data, &["videobonusDetail", "bonusId"]).map(Source::Bonus)
}

/// The live encoder of a channel's link name.
fn encoder_for_slug(slug: &str) -> Option<&'static str> {
    Some(match slug {
        "ct1" => "CH_1",
        "ct2" => "CH_2",
        "ct24" => "CH_24",
        "ct4" | "sport" | "ctsport" => "CH_4",
        _ => return None,
    })
}

/// The site's title without the `| Česká televize` suffix.
fn page_title(html: &str) -> Option<String> {
    let t = meta(html, &["og:title"])?;
    let site = meta(html, &["og:site_name"]).unwrap_or_else(|| "Česká televize".into());
    let cut = [format!(" — {site}"), format!(" | {site}"), format!(" - {site}")]
        .iter()
        .filter_map(|s| t.find(s.as_str()))
        .min()
        .unwrap_or(t.len());
    Some(t[..cut].trim().to_string())
}

fn api_error(status: u16, v: &Value) -> ExtractError {
    let msg = jstr(v, &["message"]).or_else(|| jstr(v, &["error"])).unwrap_or_default();
    let low = msg.to_lowercase();
    if status == 403 || status == 451 || low.contains("territory") || low.contains("geo") || low.contains("region") {
        ExtractError::new("GEO_BLOCKED", "Česká televize: this programme is only available in the Czech Republic")
    } else if status == 404 {
        ExtractError::unavailable("Česká televize: no video with this IDEC")
    } else {
        ExtractError::unavailable(format!("Česká televize: the player refused this video ({status} {msg})"))
    }
}

async fn vod(http: &Http, page: &str, idec: &str, title: Option<String>, description: Option<String>) -> Result<Media> {
    let (status, v) = http.get_json_status(&format!("{VOD_API}/{}?{STREAM_QUERY}", crate::extract::util::enc(idec)), &[("Referer", page)]).await?;
    if !(200..300).contains(&status) {
        return Err(api_error(status, &v));
    }
    let streams = v["streams"].as_array().cloned().unwrap_or_default();
    let mut formats = Vec::new();
    let mut drm_only = false;
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for (n, s) in streams.iter().enumerate() {
        let Some(u) = jstr(s, &["url"]) else { continue };
        if u.contains("drmOnly=true") {
            drm_only = true;
            continue;
        }
        formats.push(Format::hls(if n == 0 { "hls".into() } else { format!("hls-{n}") }.as_str(), &u));
        if let Some(ad) = jstr(s, &["audioDescriptionUrl"]).filter(|a| !a.contains("drmOnly=true")) {
            let mut f = Format::hls(&format!("hls-audioDescription-{n}"), &ad);
            f.preference = Some(-10);
            f.format_note = Some("audio description".into());
            formats.push(f);
        }
        for sub in s["subtitles"].as_array().into_iter().flatten() {
            let lang = jstr(sub, &["language"]).or_else(|| jstr(sub, &["lang"])).unwrap_or_else(|| "cs".into());
            for f in sub["files"].as_array().into_iter().flatten() {
                if let Some(su) = jstr(f, &["url"]) {
                    let ext = jstr(f, &["format"]).map(|x| x.to_ascii_lowercase()).unwrap_or_else(|| "vtt".into());
                    subtitles.entry(lang.clone()).or_default().push(Subtitle { url: su, ext, name: None });
                }
            }
            if let Some(su) = jstr(sub, &["url"]) {
                subtitles.entry(lang.clone()).or_default().push(Subtitle { url: su, ext: "vtt".into(), name: None });
            }
        }
    }
    if formats.is_empty() {
        return Err(if drm_only { ExtractError::drm("Česká televize") } else { ExtractError::unavailable("Česká televize: this programme has no streams") });
    }
    Ok(Media {
        id: jstr(&v, &["externalId"]).unwrap_or_else(|| idec.to_string()),
        title: title.or_else(|| jstr(&v, &["title"])).unwrap_or_else(|| idec.to_string()),
        extractor: "CeskaTelevize".into(),
        webpage_url: page.to_string(),
        description,
        channel: jstr(&v, &["showTitle"]),
        duration: jnum(&v, &["duration"]),
        thumbnail: jstr(&v, &["previewImageUrl"]),
        formats,
        subtitles,
        ..Default::default()
    })
}

async fn live(http: &Http, page: &str, encoder: &str, next: &Value) -> Result<Media> {
    let (status, v) = http.get_json_status(&format!("{LIVE_API}/{encoder}?{STREAM_QUERY}"), &[("Referer", page)]).await?;
    if !(200..300).contains(&status) {
        return Err(api_error(status, &v));
    }
    if v["isBlocked"].as_bool() == Some(true) {
        return Err(ExtractError::new("GEO_BLOCKED", "Česká televize: this broadcast is only available in the Czech Republic"));
    }
    let main = jstr(&v, &["streamUrls", "main"]).ok_or_else(|| ExtractError::unavailable("Česká televize: the channel gave no stream"))?;
    if main.contains("drmOnly=true") {
        return Err(ExtractError::drm("Česká televize"));
    }
    let cur = &next["props"]["pageProps"]["data"]["liveBroadcast"]["current"];
    let channel = jstr(cur, &["channelSettings", "channelName"]).or_else(|| jstr(cur, &["assignedToChannel", "channelName"]));
    let show = jstr(cur, &["title"]);
    Ok(Media {
        id: encoder.to_string(),
        title: match (&channel, &show) {
            (Some(c), Some(s)) => format!("{c}: {s}"),
            (Some(c), None) => c.clone(),
            (None, Some(s)) => s.clone(),
            _ => encoder.to_string(),
        },
        extractor: "CeskaTelevize".into(),
        webpage_url: page.to_string(),
        description: jstr(cur, &["description"]),
        channel,
        is_live: Some(true),
        formats: vec![Format::hls("hls", &main)],
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    // The old embed player names the IDEC in its query.
    if let Some(idec) = query_param(url, "IDEC").filter(|_| url.contains("iFramePlayer")) {
        return vod(http, url, &idec, None, None).await.map(Extracted::Video);
    }
    // Old live links (`/ivysilani/zive/ct4/`) now redirect to the catalogue: their channel's encoder directly.
    let parts = path_parts(url);
    if let Some(pos) = parts.iter().position(|p| p == "zive") {
        if let Some(enc) = parts.get(pos + 1).and_then(|s| encoder_for_slug(s)) {
            let (page, html) = http.get_text(url, &[]).await.unwrap_or_else(|_| (url.to_string(), String::new()));
            if !path_parts(&page).iter().any(|p| p == "zive") {
                let next = next_data(&html).unwrap_or(Value::Null);
                return live(http, url, enc, &next).await.map(Extracted::Video);
            }
        }
    }
    let (page, html) = http.get_text(url, &[]).await?;
    let live_page = path_parts(&page).iter().any(|p| p == "zive");
    let next = next_data(&html).ok_or_else(|| ExtractError::unavailable("Česká televize: no player data on this page"))?;
    let src = source(&next, live_page).ok_or_else(|| ExtractError::unavailable("Česká televize: no video on this page"))?;
    let m = match src {
        Source::Live(enc) => live(http, &page, &enc, &next).await?,
        Source::Idec(idec) => {
            let desc = meta(&html, &["og:description"]).map(|d| d.replace('\u{a0}', " "));
            vod(http, &page, &idec, page_title(&html), desc).await?
        }
        Source::Bonus(id) => {
            return Err(ExtractError::unavailable(format!("Česká televize: bonus video {id} is not supported by the current player API")));
        }
    };
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert!(matches("http://www.ceskatelevize.cz/ivysilani/10441294653-hyde-park-civilizace/215411058090502/bonus/20641-bonus-01-en"));
        assert!(matches("http://www.ceskatelevize.cz/zive/ct1/"));
        assert!(matches("http://www.ceskatelevize.cz/ivysilani/zive/ct4/"));
        assert!(matches("http://www.ceskatelevize.cz/porady/10520528904-queer/215562210900007-bogotart/"));
        assert!(matches("http://www.ceskatelevize.cz/ivysilani/embed/iFramePlayer.php?hash=d6a3&IDEC=217 562 22150/0004&channelID=1"));
        assert!(!matches("https://www.ceskatelevize.cz/"));
        assert!(!matches("https://www.ceskatelevize.cz/porady/"));
    }

    #[test]
    fn next_data_sources() {
        let html = r#"<script id="__NEXT_DATA__" type="application/json">{"props":{"pageProps":{"data":{"episode":{"idec":"215562210900007","show":{"idec":"222562210900020"}}},"extra":{"idec":"215562210900007"}}}}</script>"#;
        let n = next_data(html).unwrap();
        assert_eq!(source(&n, false), Some(Source::Idec("215562210900007".into())));
        let live: Value = serde_json::from_str(r#"{"props":{"pageProps":{"data":{"liveBroadcast":{"id":"CH_1","current":{"encoder":"CH_1","title":"Studio 6"}}}}}}"#).unwrap();
        assert_eq!(source(&live, true), Some(Source::Live("CH_1".into())));
        let bonus: Value = serde_json::from_str(r#"{"props":{"pageProps":{"data":{"videobonusDetail":{"bonusId":"20641"}}}}}"#).unwrap();
        assert_eq!(source(&bonus, false), Some(Source::Bonus("20641".into())));
        let page = r#"<meta property="og:title" content="Queer | Bogotart | Česká televize"><meta property="og:site_name" content="Česká televize">"#;
        assert_eq!(page_title(page).as_deref(), Some("Queer | Bogotart"));
        assert_eq!(api_error(403, &Value::Null).code, "GEO_BLOCKED");
    }
}
