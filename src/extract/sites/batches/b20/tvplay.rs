//! TV3 Play / TVPlay Home (`play.tv3.lt`, `tv3play.skaties.lv`, `play.tv3.ee`: `...,episode-<id>`, `,clip-<id>`,
//! `lives/...,programme-<id>`) through the site's product API (an HLS stream), and the old MTG services
//! (`tvplay.lv/parraides/...`, `tv3play.ee/sisu/...`, `play.tv3.lt/programos/...`, `mtg:<id>`) through
//! `playapi.mtgx.tv`. Much of the catalogue plays only in the Baltic country of the site (answered GEO_BLOCKED).

use super::common::{get_status, re};
use crate::extract::util::{date_from_unix, jnum, jstr, unix_from_iso, url_ext, url_join};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle, Thumbnail};
use serde_json::Value;
use std::sync::OnceLock;

/// TVPlay Home: (country, live, id).
fn home(url: &str) -> Option<(String, bool, String)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"^https?://(?:tv3?)?play\.(?:tv3|skaties)\.(lv|lt|ee)/(lives/)?[^?#&]+(?:episode|programme|clip)-(\d+)").captures(url)?;
    Some((c[1].to_string(), c.get(2).is_some(), c[3].to_string()))
}

/// The old MTG link's video id.
fn mtg(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(
        &RE,
        r"^(?:mtg:|https?://(?:www\.)?(?:tvplay(?:\.skaties)?\.lv(?:/parraides)?|(?:tv3play|play\.tv3)\.lt(?:/programos)?|tv3play(?:\.tv3)?\.ee/sisu)/(?:[^/]+/)+)(\d+)",
    )
    .captures(url)?;
    Some(c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    home(url).is_some() || mtg(url).is_some()
}

/// `Series (year) | S01E08: Title`, as the site's player shows it, or the plain title.
fn home_title(d: &Value) -> Option<String> {
    let s = &d["season"];
    match (jstr(s, &["serial", "title"]), jnum(s, &["serial", "year"]), jnum(s, &["number"]), jnum(d, &["episode"]), jstr(d, &["title"])) {
        (Some(series), Some(y), Some(sn), Some(ep), Some(t)) => Some(format!("{series} ({y}) | S{:02}E{:02}: {t}", sn as i64, ep as i64)),
        (.., t) => t,
    }
}

async fn api_json(http: &Http, url: &str) -> Result<Value> {
    let (status, _, body) = get_status(http, url, &[("Accept", "application/json")]).await?;
    let v: Value = serde_json::from_str(&body).unwrap_or_default();
    match status {
        200..=299 => Ok(v),
        404 => Err(ExtractError::unavailable("TVPlay: this video isn't available (any more)")),
        401 => Err(ExtractError::login("TVPlay: this video needs a subscription; pass --cookies from a signed-in browser")),
        403 => {
            let code = jstr(&v, &["code"]).unwrap_or_default();
            if code.contains("GEO") || code.contains("COUNTRY") || code.is_empty() {
                Err(ExtractError::new("GEO_BLOCKED", "TVPlay: this video plays only in its Baltic country (try --proxy)"))
            } else {
                Err(ExtractError::login(format!("TVPlay: {code} (this video may need a subscription; pass --cookies)")))
            }
        }
        s => Err(ExtractError::new("HTTP_STATUS", format!("TVPlay: the API answered {s}"))),
    }
}

async fn extract_home(http: &Http, url: &str, country: &str, live: bool, id: &str) -> Result<Extracted> {
    let api = if live { "lives/programmes" } else { "vods" };
    let d = api_json(http, &url_join(url, &format!("/api/products/{api}/{id}?platform=BROWSER&lang={}", country.to_ascii_uppercase()))).await?;
    let stream_id = if live { jstr(&d, &["programRecordingId"]).ok_or_else(|| ExtractError::unavailable("TVPlay: no recording of this programme"))? } else { id.to_string() };
    let video_type = if live { "CATCHUP" } else { "MOVIE" };
    let s = api_json(http, &url_join(url, &format!("/api/products/{stream_id}/videos/playlist?videoType={video_type}&platform=BROWSER"))).await?;
    // The current catalogue comes with FairPlay/Widevine/PlayReady licences only (the HLS is SAMPLE-AES).
    if s["drm"].as_object().is_some_and(|d| !d.is_empty()) {
        return Err(ExtractError::drm("TVPlay"));
    }
    let src = jstr(&s, &["sources", "HLS", "0", "src"]).ok_or_else(|| ExtractError::unavailable("TVPlay: no stream for this video"))?;
    let src = if src.starts_with("//") { format!("https:{src}") } else { src };
    let mut thumbnails: Vec<Thumbnail> = Vec::new();
    for k in ["galary", "gallery", "images", "artworks"] {
        if let Some(o) = d[k].as_object() {
            for v in o.values().flat_map(|v| v.as_array().into_iter().flatten()) {
                for key in ["miniUrl", "mainUrl"] {
                    if let Some(u) = jstr(v, &[key]) {
                        let u = if u.starts_with("//") { format!("https:{u}") } else { u };
                        if u.starts_with("http") && !thumbnails.iter().any(|t| t.url == u) {
                            thumbnails.push(Thumbnail { url: u, width: None, height: None });
                        }
                    }
                }
            }
        }
    }
    let ts = jstr(&d, &["since"]).and_then(|t| unix_from_iso(&t));
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title: home_title(&d).unwrap_or_else(|| id.to_string()),
        extractor: "TVPlayHome".into(),
        webpage_url: url.to_string(),
        description: jstr(&d, &["description"]).or_else(|| jstr(&d, &["lead"])),
        uploader: jstr(&d, &["season", "serial", "title"]),
        duration: jnum(&d, &["duration"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnail: thumbnails.first().map(|t| t.url.clone()),
        thumbnails,
        formats: vec![Format::hls("hls", &src)],
        ..Default::default()
    }))
}

/// Formats of an MTG `streams` answer (HDS and RTMP links skipped).
fn mtg_formats(streams: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    for (id, u) in streams["streams"].as_object().into_iter().flatten() {
        let Some(u) = u.as_str().filter(|u| u.starts_with("http")) else { continue };
        match url_ext(u).as_deref() {
            Some("m3u8") => out.push(Format::hls("hls", u)),
            Some("f4m") => {}
            ext => {
                let mut f = Format::http(id, u, ext.unwrap_or("mp4"));
                f.preference = Some(match id.as_str() {
                    "high" => 2,
                    "medium" => 1,
                    _ => 0,
                });
                out.push(f);
            }
        }
    }
    out
}

async fn extract_mtg(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let video = api_json(http, &format!("http://playapi.mtgx.tv/v3/videos/{id}")).await?;
    let title = jstr(&video, &["title"]).ok_or_else(|| ExtractError::unavailable("TVPlay: this video is gone (the MTG service has closed)"))?;
    let (status, _, body) = get_status(http, &format!("http://playapi.mtgx.tv/v3/videos/stream/{id}"), &[]).await?;
    let streams: Value = serde_json::from_str(&body).unwrap_or_default();
    if status == 403 {
        return Err(ExtractError::unavailable(format!("TVPlay: {}", jstr(&streams, &["msg"]).unwrap_or_else(|| "access refused".into()))));
    }
    let formats = mtg_formats(&streams);
    if formats.is_empty() && video["is_geo_blocked"].as_bool() == Some(true) {
        return Err(ExtractError::new("GEO_BLOCKED", "TVPlay: this video might not be available in your country (try --proxy)"));
    }
    let mut subtitles = std::collections::BTreeMap::new();
    if let Some(sami) = jstr(&video, &["sami_path"]) {
        static RE: OnceLock<regex::Regex> = OnceLock::new();
        let lang = re(&RE, r"_([a-z]{2})\.xml").captures(&sami).map(|c| c[1].to_string()).unwrap_or_else(|| "lv".into());
        subtitles.insert(lang, vec![Subtitle { url: sami, ext: "xml".into(), name: None }]);
    }
    let ts = jstr(&video, &["created_at"]).and_then(|t| unix_from_iso(&t));
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title,
        extractor: "mtg".into(),
        webpage_url: url.to_string(),
        description: jstr(&video, &["description"]),
        uploader: jstr(&video, &["format_title"]),
        duration: jnum(&video, &["duration"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        view_count: jnum(&video, &["views", "total"]).map(|v| v as u64),
        age_limit: jnum(&video, &["age_limit"]).map(|a| a as u32),
        thumbnail: jstr(&video, &["_links", "image", "href"]).map(|h| h.replace("{size}", "1280x720")),
        formats,
        subtitles,
        ..Default::default()
    }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some((country, live, id)) = home(url) {
        return extract_home(http, url, &country, live, &id).await;
    }
    let id = mtg(url).ok_or_else(|| ExtractError::unsupported(url))?;
    extract_mtg(http, url, &id).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links() {
        assert_eq!(
            home("https://play.tv3.lt/series/gauju-karai-karveliai,serial-2343791/serija-8,episode-2343828"),
            Some(("lt".into(), false, "2343828".into()))
        );
        assert_eq!(
            home("https://play.tv3.lt/lives/tv6-lt,live-2838694/optibet-a-lygos-rungtynes-marijampoles-suduva--vilniaus-riteriai,programme-3422014"),
            Some(("lt".into(), true, "3422014".into()))
        );
        assert_eq!(home("https://tv3play.skaties.lv/clips/tv3-zinas-valsti-lidz-15novembrim-bus-majsede,clip-3464509").map(|h| h.2), Some("3464509".into()));
        assert_eq!(home("https://play.tv3.ee/series/_,serial-2654462/_,episode-2654474").map(|h| h.0), Some("ee".into()));
        assert_eq!(mtg("http://www.tvplay.lv/parraides/vinas-melo-labak/418113?autostart=true").as_deref(), Some("418113"));
        assert_eq!(mtg("http://play.tv3.lt/programos/moterys-meluoja-geriau/409229?autostart=true").as_deref(), Some("409229"));
        assert_eq!(mtg("http://www.tv3play.ee/sisu/kodu-keset-linna/238551?autostart=true").as_deref(), Some("238551"));
        assert_eq!(mtg("https://tvplay.skaties.lv/vinas-melo-labak/418113/?autostart=true").as_deref(), Some("418113"));
        assert_eq!(mtg("http://tv3play.tv3.ee/sisu/kodu-keset-linna/238551?autostart=true").as_deref(), Some("238551"));
        assert_eq!(mtg("mtg:418113").as_deref(), Some("418113"));
        assert!(mtg("https://play.tv3.lt/series/gauju-karai-karveliai,serial-2343791/serija-8,episode-2343828").is_none());
        assert!(!matches("https://play.tv3.lt/"));
    }

    #[test]
    fn answers() {
        let d = json!({"title":"Serija 8","episode":8,"season":{"number":1,"serial":{"title":"Gaujų karai. Karveliai","year":2021}}});
        assert_eq!(home_title(&d).as_deref(), Some("Gaujų karai. Karveliai (2021) | S01E08: Serija 8"));
        assert_eq!(home_title(&json!({"title":"Clip"})).as_deref(), Some("Clip"));
        let s = json!({"streams":{"medium":"http://x/a.mp4","hls":"http://x/a.m3u8","hds":"http://x/a.f4m","rtmp":"rtmp://x/a"}});
        let f = mtg_formats(&s);
        assert_eq!(f.len(), 2);
    }
}
