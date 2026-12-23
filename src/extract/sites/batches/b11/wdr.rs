//! WDR (`wdr.de`, `sportschau.de`, `kinder.wdr.de`, `wdrmaus.de`): the media asset JSONP the WDR player loads
//! (`deviceids-medp.wdr.de/ondemand/<n>/<id>.js`, or a page's `.assetjsonp`), with its HLS ladder, MP4 file and
//! subtitles. Pages are read for the players they hold (`data-extension-ard`), or else as a list of the video pages
//! they link to; the Elefantenseite's films come from its table of contents. Programmes cleared only for Germany
//! answer GEO_BLOCKED from elsewhere.

use super::common::search;
use crate::extract::util::{abs_url, date_from_unix, host, html_unescape, json_after, jstr, meta, path_parts, url_ext, url_join};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;

enum Kind {
    /// The asset JSONP itself.
    Asset,
    /// A page holding players or links to them.
    Page,
    /// `wdrmaus.de/elefantenseite/#<id>`.
    Elefant(String),
}

fn kind(url: &str) -> Option<Kind> {
    let h = host(url);
    let p = path_parts(url);
    let last = p.last().map(String::as_str).unwrap_or("");
    if h == "deviceids-medp.wdr.de" {
        return (p.first().map(String::as_str) == Some("ondemand") && last.ends_with(".js")).then_some(Kind::Asset);
    }
    if h == "kinder.wdr.de" && last.ends_with(".assetjsonp") && p.first().map(String::as_str) != Some("mediathek") {
        return Some(Kind::Asset);
    }
    if h == "wdrmaus.de" {
        if p.first().map(String::as_str) == Some("elefantenseite") {
            let frag = url.split_once('#').map(|(_, f)| f).filter(|f| !f.is_empty())?;
            return Some(Kind::Elefant(frag.to_string()));
        }
        return Some(Kind::Page);
    }
    let wdr_host = Regex::new(r"^(?:www\d?\.)?(?:(?:kinder\.)?wdr\d?|sportschau)\.de$").unwrap();
    (wdr_host.is_match(&h) && last.ends_with(".html")).then_some(Kind::Page)
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// The asset JSONP URL of a WDR clip id (`mdb-1557833` or `1557833`).
fn asset_url(id: &str) -> String {
    let id = id.trim_start_matches("mdb-");
    let n = id.len().max(5);
    format!("https://deviceids-medp.wdr.de/ondemand/{}/{id}.js", &id[..n.saturating_sub(4).min(id.len())])
}

/// The JSON inside `$mediaObject.jsonpHelper.storeAndPlay({...})`.
fn strip_jsonp(s: &str) -> Option<Value> {
    json_after(s, "(").or_else(|| serde_json::from_str(s.trim()).ok())
}

fn media_from_asset(asset: &Value, webpage_url: &str) -> Result<Media> {
    let tracker = &asset["trackerData"];
    let res = &asset["mediaResource"];
    let mut formats = Vec::new();
    for kind in ["dflt", "alt"] {
        for tag in ["videoURL", "audioURL"] {
            let Some(u) = jstr(res, &[kind, tag]).map(|u| abs_url(&u)) else { continue };
            if formats.iter().any(|f: &Format| f.url == u) {
                continue;
            }
            let ext = url_ext(&u).unwrap_or_default();
            let mut f = match ext.as_str() {
                "m3u8" => Format::hls("hls", &u),
                "f4m" | "smil" => continue,
                "" => Format::http(&format!("http-{kind}"), &u, "mp4"),
                e => Format::http(&format!("http-{kind}"), &u, e),
            };
            if tag == "audioURL" {
                let codec = if ext == "mp3" { "mp3" } else { "aac" };
                f = f.audio_only(codec);
            }
            formats.push(f);
        }
    }
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    let mut add_sub = |u: String| {
        let u = abs_url(&u);
        let ext = url_ext(&u).unwrap_or_else(|| "ttml".into());
        let ext = if ext == "xml" { "ttml".to_string() } else { ext };
        let list = subtitles.entry("de".into()).or_default();
        if !list.iter().any(|s| s.url == u) {
            list.push(Subtitle { url: u, ext, name: None });
        }
    };
    if let Some(u) = jstr(res, &["captionURL"]) {
        add_sub(u);
    }
    for u in res["captionsHash"].as_object().into_iter().flat_map(|m| m.values()) {
        if let Some(u) = u.as_str() {
            add_sub(u.to_string());
        }
    }
    let is_live = asset["mediaType"].as_str() == Some("live");
    let id = jstr(tracker, &["trackerClipId"]).unwrap_or_else(|| "wdr".into());
    let title = jstr(tracker, &["trackerClipTitle"]).unwrap_or_else(|| id.clone());
    // `trackerClipAirTime`: `25.07.2022 01:35`.
    let upload_date = jstr(tracker, &["trackerClipAirTime"])
        .and_then(|t| Regex::new(r"(\d{2})\.(\d{2})\.(\d{4})").unwrap().captures(&t).map(|c| format!("{}{}{}", &c[3], &c[2], &c[1])));
    let thumb = jstr(res, &["previewImage"]).map(|u| abs_url(&u).replace("%%FORMAT%%", "ARDFotogalerie"));
    if formats.is_empty() {
        return Err(ExtractError::unavailable("WDR: no streams for this clip"));
    }
    Ok(Media {
        id,
        title,
        extractor: "wdr".into(),
        webpage_url: webpage_url.to_string(),
        upload_date: if is_live { None } else { upload_date },
        is_live: Some(is_live),
        duration: res["duration"].as_f64(),
        thumbnail: thumb,
        subtitles,
        formats,
        ..Default::default()
    })
}

async fn from_asset(http: &Http, asset_url: &str, webpage_url: &str) -> Result<Extracted> {
    let (_, body) = http.get_text(asset_url, &[]).await?;
    let asset = strip_jsonp(&body).ok_or_else(|| ExtractError::parse("WDR: unreadable media asset"))?;
    let mut m = media_from_asset(&asset, webpage_url)?;
    // Germany-only programmes (`/de/` in the path) answer 403 elsewhere.
    if m.formats.iter().any(|f| f.url.contains("/de/") || f.url.contains("/deChAt/")) {
        if let Some(f) = m.formats.iter().find(|f| f.protocol == crate::extract::Protocol::M3u8) {
            if let Err(e) = http.get_text(&f.url, &[]).await {
                if matches!(e.code, "HTTP_FORBIDDEN" | "GEO_BLOCKED") {
                    return Err(ExtractError::new("GEO_BLOCKED", "WDR: this programme plays only in Germany (try --proxy)"));
                }
            }
        }
    }
    m.upload_date = m.upload_date.or_else(|| m.timestamp.map(date_from_unix));
    Ok(Extracted::Video(m))
}

/// The players on a page: each one's asset URL (from `data-extension-ard`).
fn page_players(html: &str) -> Vec<String> {
    let re = Regex::new(r#"(?s)class=["'](?:mediaLink|wdrrPlayerPlayBtn|videoButton)\b[^>]*?data-extension(?:-ard)?=(?:'([^']+)'|"([^"]+)")"#).unwrap();
    let url_re = Regex::new(r#"['"]url['"]\s*:\s*['"]([^'"]+)['"]"#).unwrap();
    let ref_re = Regex::new(r#"['"]ref['"]\s*:\s*['"](mdb-\d+)['"]"#).unwrap();
    let mut out = Vec::new();
    for c in re.captures_iter(html) {
        let data = html_unescape(c.get(1).or_else(|| c.get(2)).map(|m| m.as_str()).unwrap_or(""));
        let target = if let Some(r) = ref_re.captures(&data) {
            Some(asset_url(&r[1]))
        } else {
            url_re.captures(&data).map(|u| abs_url(&u[1]))
        };
        if let Some(t) = target {
            if !out.contains(&t) {
                out.push(t);
            }
        }
    }
    out
}

/// A page's inline asset (`gseaInlineMediaData["mdb-..."] = {...}`), when the player's data is in the page itself.
fn inline_asset(html: &str, clip: &str) -> Option<Value> {
    json_after(html, &format!("gseaInlineMediaData[\"{clip}\"] ="))
}

async fn extract_page(http: &Http, url: &str) -> Result<Extracted> {
    let (final_url, html) = http.get_text(url, &[]).await?;
    let players = page_players(&html);
    let display_id = path_parts(&final_url).last().map(|s| s.trim_end_matches(".html").trim_end_matches(".php5").to_string()).unwrap_or_else(|| "wdrmaus".into());
    let title = meta(&html, &["og:title", "twitter:title"]);
    if players.len() == 1 {
        let a = &players[0];
        // An inline asset spares a request (and is all there is for some live streams).
        if let Some(clip) = search(a, &[r"/(\d+)\.js$"]).map(|n| format!("mdb-{n}")) {
            if let Some(asset) = inline_asset(&html, &clip) {
                return Ok(Extracted::Video(media_from_asset(&asset, &final_url)?));
            }
        }
        return from_asset(http, a, &final_url).await;
    }
    let entries: Vec<Entry> = if !players.is_empty() {
        players.iter().map(|a| Entry { url: a.clone(), ..Default::default() }).collect()
    } else {
        // A show's page: the video pages it links to.
        let link = Regex::new(r#"<a[^>]+\bhref=["']([^"']+\.html)["'][^>]+\bdata-extension(?:-ard)?="#).unwrap();
        let mut seen = Vec::new();
        for c in link.captures_iter(&html) {
            let u = url_join(&final_url, &c[1]);
            if u.split('#').next() != final_url.split('#').next() && !seen.contains(&u) {
                seen.push(u);
            }
        }
        seen.into_iter().map(|u| Entry { url: u, ..Default::default() }).collect()
    };
    if entries.is_empty() {
        return Err(ExtractError::unavailable("WDR: no video on this page"));
    }
    Ok(Extracted::Playlist(Playlist {
        id: display_id.clone(),
        title: title.unwrap_or(display_id),
        extractor: "wdr:page".into(),
        webpage_url: final_url,
        entries,
        ..Default::default()
    }))
}

async fn extract_elefant(http: &Http, id: &str, url: &str) -> Result<Extracted> {
    let toc = http.get_json("https://www.wdrmaus.de/elefantenseite/data/tableOfContentsJS.php5", &[]).await?;
    let path = jstr(&toc, &[id, "xmlPath"]).ok_or_else(|| ExtractError::unavailable("WDR Elefantenseite: no entry in the table of contents for this link"))?;
    let (_, xml) = http.get_text(&format!("https://www.wdrmaus.de/elefantenseite/{path}"), &[]).await?;
    let zmdb = search(&xml, &[r"(?s)<movie>.*?<zmdb_url>\s*(?:<!\[CDATA\[)?\s*(https?://[^<\]\s]+)"])
        .ok_or_else(|| ExtractError::unavailable(format!("WDR Elefantenseite: {id} is not a video")))?;
    from_asset(http, &zmdb, url).await
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Asset => from_asset(http, url, url).await,
        Kind::Elefant(id) => extract_elefant(http, &id, url).await,
        Kind::Page => extract_page(http, url).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_assets_and_players() {
        assert!(matches!(kind("http://deviceids-medp.wdr.de/ondemand/155/1557833.js"), Some(Kind::Asset)));
        assert!(matches!(kind("https://kinder.wdr.de/tv/die-sendung-mit-der-maus/av/x-100.assetjsonp"), Some(Kind::Asset)));
        assert!(matches!(kind("http://www1.wdr.de/mediathek/video/sendungen/aktuelle-stunde/aktuelle-stunde-120.html"), Some(Kind::Page)));
        assert!(matches!(kind("http://www.sportschau.de/handballem2018/audio-vorschau-100.html"), Some(Kind::Page)));
        assert!(matches!(kind("https://kinder.wdr.de/tv/die-sendung-mit-dem-elefanten/av/video-folge---astronaut-100.html"), Some(Kind::Page)));
        assert!(matches!(kind("http://www.wdrmaus.de/aktuelle-sendung/index.php5"), Some(Kind::Page)));
        assert!(matches!(kind("http://www.wdrmaus.de/elefantenseite/#elefantenkino_wippe"), Some(Kind::Elefant(ref i)) if i == "elefantenkino_wippe"));
        assert!(kind("https://www1.wdr.de/").is_none());
        assert_eq!(asset_url("mdb-2741028"), "https://deviceids-medp.wdr.de/ondemand/274/2741028.js");
        assert_eq!(asset_url("1557833"), "https://deviceids-medp.wdr.de/ondemand/155/1557833.js");
        assert_eq!(asset_url("86997"), "https://deviceids-medp.wdr.de/ondemand/8/86997.js");
        let html = r##"<a class="mediaLink video" data-extension-ard='{"mediaObj":{"type":"inline","ref":"mdb-2741028"}}'>
            <a href="#" class="videoButton play" data-extension-ard="{ 'mediaObj': { 'url': 'https://kinder.wdr.de/a-100.assetjsonp'}}">"##;
        assert_eq!(page_players(html), vec!["https://deviceids-medp.wdr.de/ondemand/274/2741028.js".to_string(), "https://kinder.wdr.de/a-100.assetjsonp".into()]);
        let asset = strip_jsonp(r#"$mediaObject.jsonpHelper.storeAndPlay({"mediaType":"vod","mediaResource":{"dflt":{"videoURL":"//x/master.m3u8"},
            "alt":{"videoURL":"//x/a.mp4"},"captionURL":"//x/s.xml","duration":60},"trackerData":{"trackerClipId":"mdb-1","trackerClipTitle":"T","trackerClipAirTime":"25.07.2022 01:35"}});"#).unwrap();
        let m = media_from_asset(&asset, "https://x/").unwrap();
        assert_eq!((m.id.as_str(), m.title.as_str(), m.upload_date.as_deref(), m.formats.len()), ("mdb-1", "T", Some("20220725"), 2));
        assert_eq!(m.subtitles["de"][0].ext, "ttml");
        assert_eq!(m.formats[1].url, "https://x/a.mp4");
    }
}
