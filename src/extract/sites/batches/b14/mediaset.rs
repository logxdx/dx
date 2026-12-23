//! Mediaset Infinity (`mediasetinfinity.mediaset.it/video|movie/.../<slug>_F<guid>`, the old `mediasetplay` domain,
//! the `/player/index.html?programGuid=` embeds, `mediaset:<guid>`) and its programme pages (`.../<slug>_SE<id>`,
//! with `,ST<season>` and `,sb<sub-brand>`). Videos come from ThePlatform (`link.theplatform.eu`, SMIL answers for
//! MP4, DASH and HLS) and the metadata from Mediaset's programme feed. Most programmes play only in Italy (GEO_BLOCKED)
//! and many are DRM-protected; the clear HLS that sits beside a FairPlay one is used when it exists, as yt-dlp does.

use crate::extract::util::{host, html_title, jnum, jstr, path_parts, query_param, url_join};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle, Thumbnail};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

const ASSET_TYPES: &str = "geoNo:HD,browser,geoIT|geoNo:HD,geoIT|geoNo:SD,browser,geoIT|geoNo:SD,geoIT|geoNo|HD|SD";
const FEED: &str = "https://feed.entertainment.tv.theplatform.eu/f/PR1GhC/mediaset-prod-all-programs-v2";

fn is_guid(s: &str) -> bool {
    s.len() == 16 && s.starts_with('F') && s[1..].chars().all(|c| c.is_ascii_digit() || c.is_ascii_uppercase())
}

#[derive(Debug, PartialEq)]
enum Kind {
    Video(String),
    /// A programme page: (series id, season id, sub-brand id).
    Show(String, Option<String>, Option<String>),
}

fn kind(url: &str) -> Option<Kind> {
    if let Some(g) = url.strip_prefix("mediaset:") {
        return is_guid(g).then(|| Kind::Video(g.to_string()));
    }
    let h = host(url);
    if !(h.ends_with(".mediaset.it") || h == "mediaset.it") || h.matches('.').count() < 2 {
        return None;
    }
    let p = path_parts(url);
    let first = p.first().map(String::as_str)?;
    match first {
        "video" | "on-demand" | "movie" if p.len() >= 3 => {
            let last = p.last()?;
            let g = last.rsplit('_').next()?;
            (last.contains('_') && is_guid(g)).then(|| Kind::Video(g.to_string()))
        }
        "player" => {
            let g = query_param(url, "programGuid")?;
            is_guid(&g).then_some(Kind::Video(g))
        }
        "fiction" | "programmi-tv" | "serie-tv" | "kids" => {
            static RE: OnceLock<Regex> = OnceLock::new();
            let re = RE.get_or_init(|| Regex::new(r"^[a-z-]+_SE(\d{12})(?:,ST(\d{12}))?(?:,sb(\d{9}))?$").unwrap());
            let c = re.captures(p.last()?)?;
            Some(Kind::Show(c[1].to_string(), c.get(2).map(|m| m.as_str().to_string()), c.get(3).map(|m| m.as_str().to_string())))
        }
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// One SMIL answer: media links (with the `vod05t` → `vod05` fix-up yt-dlp makes), captions, or an exception.
struct Smil {
    srcs: Vec<String>,
    subs: Vec<(String, String)>,
    exception: Option<(String, String)>,
    title: Option<String>,
    duration: Option<f64>,
}

fn parse_smil(xml: &str) -> Result<Smil> {
    let doc = roxmltree::Document::parse(xml).map_err(|e| ExtractError::parse(format!("Mediaset: bad SMIL ({e})")))?;
    static FIX: OnceLock<Regex> = OnceLock::new();
    let fix = FIX.get_or_init(|| Regex::new(r"(https?://vod05)t(-mediaset-it\.akamaized\.net/.+?\.mpd)\?.+").unwrap());
    let mut out = Smil { srcs: Vec::new(), subs: Vec::new(), exception: None, title: None, duration: None };
    for n in doc.descendants().filter(|n| n.is_element()) {
        match n.tag_name().name() {
            "video" => {
                if let Some(s) = n.attribute("src").filter(|s| s.starts_with("http")) {
                    let s = fix.replace(s, "$1$2").into_owned();
                    if !out.srcs.contains(&s) {
                        out.srcs.push(s);
                    }
                }
            }
            "textstream" => {
                if let Some(s) = n.attribute("src").filter(|s| s.starts_with("http")) {
                    out.subs.push((n.attribute("lang").unwrap_or("it").to_string(), s.to_string()));
                }
            }
            "meta" if n.attribute("name") == Some("title") => out.title = n.attribute("content").map(str::to_string),
            "ref" => {
                if out.duration.is_none() {
                    out.duration = n.attribute("dur").and_then(|d| d.trim_end_matches("ms").parse::<f64>().ok()).map(|ms| ms / 1000.0);
                }
                let exc = n.children().find(|c| c.tag_name().name() == "param" && c.attribute("name") == Some("exception")).and_then(|c| c.attribute("value"));
                if let Some(e) = exc {
                    out.exception = Some((e.to_string(), n.attribute("abstract").unwrap_or("").to_string()));
                }
            }
            _ => {}
        }
    }
    Ok(out)
}

/// The clear HLS playlist yt-dlp tries beside a FairPlay one (`.../hlsrc_sampleaes/hr_fp_x.m3u8` → `.../hlsrc/hr_no_x.m3u8`).
fn nodrm_hls(u: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"_sampleaes/(\w+)_fp_").unwrap());
    let out = re.replace(u, "/${1}_no_").into_owned();
    (out != u).then_some(out)
}

/// Whether a DASH manifest is encrypted.
async fn mpd_encrypted(http: &Http, u: &str) -> bool {
    match http.get_text(u, &[]).await {
        Ok((_, mpd)) => mpd.contains("ContentProtection"),
        Err(_) => true,
    }
}

async fn video(http: &Http, url: &str, guid: &str) -> Result<Extracted> {
    let tp_path = format!("PR1GhC/media/guid/2702976343/{guid}");
    let mut formats: Vec<Format> = Vec::new();
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    let (mut drm, mut geo, mut refused, mut exception, mut title, mut duration) = (false, false, false, None, None, None);
    for f in ["MPEG4", "MPEG-DASH", "M3U"] {
        let q = format!("mbr=true&formats={}&assetTypes={}&format=SMIL", crate::extract::util::enc(f), crate::extract::util::enc(ASSET_TYPES));
        let r = http.client().get(format!("https://link.theplatform.eu/s/{tp_path}?{q}")).header("User-Agent", &http.user_agent).send().await;
        let Ok(r) = r else { continue };
        let Ok(xml) = r.text().await else { continue };
        let Ok(s) = parse_smil(&xml) else { continue };
        title = title.or(s.title.clone());
        duration = duration.or(s.duration);
        if let Some(e) = s.exception {
            exception = exception.or(Some(e));
            continue;
        }
        for (lang, u) in s.subs {
            let ext = crate::extract::util::url_ext(&u).unwrap_or_else(|| "ttml".into());
            subtitles.entry(lang).or_default().push(Subtitle { url: u, ext, name: None });
        }
        for src in s.srcs {
            let path = src.split('?').next().unwrap_or(&src).to_ascii_lowercase();
            if path.ends_with(".m3u8") {
                if src.contains("_sampleaes/") {
                    drm = true;
                    if let Some(clear) = nodrm_hls(&src) {
                        if !formats.iter().any(|x| x.url == clear) && http.get_text(&clear, &[]).await.is_ok() {
                            formats.push(Format::hls("hls", &clear));
                        }
                    }
                } else if !formats.iter().any(|x| x.url == src) {
                    formats.push(Format::hls("hls", &src));
                }
            } else if path.ends_with(".mpd") {
                if mpd_encrypted(http, &src).await {
                    drm = true;
                } else if !formats.iter().any(|x| x.url == src) {
                    formats.push(Format::dash("dash", &src));
                }
            } else if path.ends_with(".mp4") {
                match http.probe(&src, &[("Range", "bytes=0-0")]).await {
                    Ok(_) => formats.push(Format::http(&format!("https-{}", formats.len()), &src, "mp4")),
                    // The file host refuses requests from outside Italy.
                    Err(e) if e.code == "HTTP_FORBIDDEN" || e.code == "GEO_BLOCKED" => geo = true,
                    Err(_) => refused = true,
                }
            }
        }
    }
    if formats.is_empty() {
        if let Some((e, t)) = exception {
            if e == "GeoLocationBlocked" {
                return Err(ExtractError::new("GEO_BLOCKED", "Mediaset: this video plays only in Italy (try --proxy)"));
            }
            if t.contains("None of the available releases match") {
                return Err(ExtractError::drm("Mediaset"));
            }
            return Err(ExtractError::unavailable(format!("Mediaset: {}", if t.is_empty() { e } else { t })));
        }
        if geo {
            return Err(ExtractError::new("GEO_BLOCKED", "Mediaset: the clear copy of this video plays only in Italy (try --proxy); the rest is DRM-protected"));
        }
        if drm {
            return Err(ExtractError::drm("Mediaset"));
        }
        let _ = refused;
        return Err(ExtractError::unavailable("Mediaset: no stream for this video"));
    }
    let feed = http.get_json(&format!("{FEED}/guid/-/{guid}"), &[]).await.unwrap_or(Value::Null);
    let thumb = feed["thumbnails"]
        .as_object()
        .and_then(|o| o.iter().find(|(k, _)| k.starts_with("image_keyframe_poster-")).and_then(|(_, v)| jstr(v, &["url"])));
    let ts = jnum(&feed, &["mediasetprogram$publishInfo", "lastPublished"])
        .or_else(|| jnum(&feed, &["pubDate"]))
        .map(|ms| (ms / 1000.0) as i64)
        .filter(|t| *t > 0);
    Ok(Extracted::Video(Media {
        id: guid.to_string(),
        title: jstr(&feed, &["title"]).or(title).unwrap_or_else(|| guid.to_string()),
        extractor: "Mediaset".into(),
        webpage_url: if url.starts_with("http") { url.to_string() } else { format!("https://mediasetinfinity.mediaset.it/video/_/_{guid}") },
        description: jstr(&feed, &["description"]).or_else(|| jstr(&feed, &["longDescription"])).filter(|d| !d.is_empty()),
        uploader: jstr(&feed, &["mediasetprogram$publishInfo", "description"]),
        uploader_id: jstr(&feed, &["mediasetprogram$publishInfo", "channel"]),
        channel: jstr(&feed, &["mediasetprogram$brandTitle"]),
        view_count: feed["mediasetprogram$numberOfViews"].as_u64(),
        duration,
        timestamp: ts,
        upload_date: ts.map(crate::extract::util::date_from_unix),
        thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), width: None, height: None }).collect(),
        thumbnail: thumb,
        formats,
        subtitles,
        ..Default::default()
    }))
}

/// The season / sub-brand links a programme page lists.
fn show_links(html: &str) -> Vec<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"href="([^<>=]+SE\d{12},ST\d{12},sb\d{9})">[^<]+<"#).unwrap());
    let mut out: Vec<String> = Vec::new();
    for c in re.captures_iter(html) {
        let u = url_join("https://mediasetinfinity.mediaset.it", &c[1]);
        if !out.contains(&u) {
            out.push(u);
        }
    }
    out
}

async fn show(http: &Http, url: &str, id: &str, st: Option<&str>, sb: Option<&str>) -> Result<Extracted> {
    let Some(sb) = sb else {
        let (page_url, html) = http.get_text(url, &[]).await?;
        let entries = show_links(&html).into_iter().map(|u| Entry { url: u, ..Default::default() }).collect();
        let title = html_title(&html).map(|t| t.split('|').next().unwrap_or("").trim().to_string()).filter(|t| !t.is_empty());
        let pid = st.unwrap_or(id).to_string();
        return Ok(Extracted::Playlist(Playlist {
            id: pid.clone(),
            title: title.unwrap_or(pid),
            extractor: "MediasetShow".into(),
            webpage_url: page_url,
            uploader: None,
            entries,
        }));
    };
    let mut entries = Vec::new();
    let mut title = None;
    for page in 0..200 {
        let lo = page * 25 + 1;
        let d = http.get_json(&format!("{FEED}?byCustomValue={{subBrandId}}{{{sb}}}&sort=:publishInfo_lastPublished|desc,tvSeasonEpisodeNumber|desc&range={lo}-{}", lo + 24), &[]).await?;
        let list = d["entries"].as_array().cloned().unwrap_or_default();
        for e in &list {
            let Some(g) = jstr(e, &["guid"]) else { continue };
            title = title.or_else(|| jstr(e, &["mediasetprogram$subBrandDescription"]));
            entries.push(Entry { url: format!("https://mediasetinfinity.mediaset.it/video/_/_{g}"), id: Some(g), title: jstr(e, &["title"]), duration: jnum(e, &["mediasetprogram$duration"]), uploader: None });
        }
        if list.len() < 25 {
            break;
        }
    }
    Ok(Extracted::Playlist(Playlist {
        id: sb.to_string(),
        title: title.unwrap_or_else(|| sb.to_string()),
        extractor: "MediasetShow".into(),
        webpage_url: url.to_string(),
        uploader: None,
        entries,
    }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Video(g) => video(http, url, &g).await,
        Kind::Show(id, st, sb) => show(http, url, &id, st.as_deref(), sb.as_deref()).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(kind("https://mediasetinfinity.mediaset.it/video/mrwronglezionidamore/episodio-1_F310575103000102"), Some(Kind::Video("F310575103000102".into())));
        assert_eq!(kind("https://mediasetinfinity.mediaset.it/movie/selvaggi/selvaggi_F006474501000101"), Some(Kind::Video("F006474501000101".into())));
        assert_eq!(kind("https://www.mediasetplay.mediaset.it/video/mrwronglezionidamore/episodio-1_F310575103000102"), Some(Kind::Video("F310575103000102".into())));
        assert_eq!(
            kind("https://static3.mediasetplay.mediaset.it/player/index.html?appKey=5ad3966b1de1c4000d5cec48&programGuid=FAFU000000665924&id=665924"),
            Some(Kind::Video("FAFU000000665924".into()))
        );
        assert_eq!(kind("mediaset:FAFU000000665924"), Some(Kind::Video("FAFU000000665924".into())));
        assert_eq!(kind("https://mediasetinfinity.mediaset.it/programmi-tv/leiene/leiene_SE000000000061"), Some(Kind::Show("000000000061".into(), None, None)));
        assert_eq!(
            kind("https://mediasetinfinity.mediaset.it/programmi-tv/leiene/iservizi_SE000000000061,ST000000002763,sb100013375"),
            Some(Kind::Show("000000000061".into(), Some("000000002763".into()), Some("100013375".into())))
        );
        assert_eq!(kind("https://www.mediaset.it/"), None);
    }

    #[test]
    fn smil_and_drm() {
        let xml = r#"<smil xmlns="http://www.w3.org/2005/SMIL21/Language"><head><meta name="title" content="Puntata del 25 maggio"/></head><body><seq><par><switch>
            <video src="https://vod05t-mediaset-it.akamaized.net/a/b.mpd?x=1" system-bitrate="0"/>
            <video src="https://vod02.msf.cdn.mediaset.net/f/hlsrc_sampleaes/hr_fp_mpl.m3u8"/>
            <ref src="x" dur="6565008ms" guid="F309013801000501"/></switch></par></seq></body></smil>"#;
        let s = parse_smil(xml).unwrap();
        assert_eq!(s.srcs[0], "https://vod05-mediaset-it.akamaized.net/a/b.mpd");
        assert_eq!((s.title.as_deref(), s.duration), (Some("Puntata del 25 maggio"), Some(6565.008)));
        assert_eq!(nodrm_hls(&s.srcs[1]).as_deref(), Some("https://vod02.msf.cdn.mediaset.net/f/hlsrc/hr_no_mpl.m3u8"));
        let err = r#"<smil><body><seq><ref src="x" title="Geographic Restriction" abstract="This content is not available in your location."><param name="exception" value="GeoLocationBlocked"/></ref></seq></body></smil>"#;
        assert_eq!(parse_smil(err).unwrap().exception.unwrap().0, "GeoLocationBlocked");
        let html = r#"<a href="/programmi-tv/leiene/iservizi_SE000000000061,ST000000002763,sb100013375">I servizi</a>"#;
        assert_eq!(show_links(html), vec!["https://mediasetinfinity.mediaset.it/programmi-tv/leiene/iservizi_SE000000000061,ST000000002763,sb100013375".to_string()]);
    }
}
