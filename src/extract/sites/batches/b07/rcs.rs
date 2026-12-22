//! RCS MediaGroup video (Corriere della Sera and its local editions, La Gazzetta dello Sport, Io Donna, Amica, LeiTV,
//! Youreporter, DOVE Viaggi): `video.corriere.it/.../<uuid>`, `viaggi.corriere.it/video/<slug>/`,
//! `video.rcs.it/video-embed/<id>`, `www.leitv.it/<section>/<slug>/`, ... The video record comes from
//! `video.<site>/video-json/<id>` (between `##start-video##` markers) or the page's `window.rcs_vp_video`; its HLS ladder,
//! MP4 and MP3 files are rewritten to the current CDN the way the site's player does. A record with no files of its own
//! but a Dailymotion copy goes to Dailymotion.

use super::common::{attrs, page};
use crate::extract::util::{html_unescape, jnum, jstr, json_after_re, meta, parse_duration, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).unwrap())
}

#[derive(Debug, PartialEq)]
struct Ref {
    /// The site the video host belongs to (`corriere.it`, `gazzetta.it`, `leitv.it`, ...).
    cdn: String,
    id: String,
}

pub fn matches(url: &str) -> bool {
    parse(url).is_some()
}

fn raw_host(url: &str) -> String {
    url::Url::parse(url).ok().and_then(|u| u.host_str().map(str::to_ascii_lowercase)).unwrap_or_default()
}

fn parse(url: &str) -> Option<Ref> {
    let h = raw_host(url);
    let p = path_parts(url);
    // RCSEmbeds: video.(rcs|corriere|corriere<x>.corriere|gazzetta|gazzanet.gazzetta).it/video-embed/<id>
    static EMBED_HOST: OnceLock<Regex> = OnceLock::new();
    if let Some(c) = re(&EMBED_HOST, r"^video\.(rcs\.it|(?:corriere\w+\.)?corriere\.it|(?:gazzanet\.)?gazzetta\.it)$").captures(&h) {
        if p.len() == 2 && p[0] == "video-embed" {
            return Some(Ref { cdn: c[1].to_string(), id: p[1].clone() });
        }
    }
    // RCS: (video|viaggi).(<edition>.)?corriere.it|(gazzanet.)?gazzetta.it/<path>/<id>
    static SITE_HOST: OnceLock<Regex> = OnceLock::new();
    if let Some(c) = re(
        &SITE_HOST,
        r"^(?:video|viaggi)\.((?:corrieredelmezzogiorno\.|corrieredelveneto\.|corrieredibologna\.|corrierefiorentino\.)?corriere\.it|(?:gazzanet\.)?gazzetta\.it)$",
    )
    .captures(&h)
    {
        if p.len() >= 2 && p[0] != "video-embed" {
            return Some(Ref { cdn: c[1].to_string(), id: p.last()?.clone() });
        }
    }
    // RCSVarious: www.(leitv|youreporter|amica).it/(<section>/)?<slug>/
    static VARIOUS: OnceLock<Regex> = OnceLock::new();
    if let Some(c) = re(&VARIOUS, r"^www\.(leitv\.it|youreporter\.it|amica\.it)$").captures(&h) {
        if (1..=2).contains(&p.len()) {
            return Some(Ref { cdn: c[1].to_string(), id: p.last()?.clone() });
        }
    }
    None
}

fn is_record_id(id: &str) -> bool {
    static UUID: OnceLock<Regex> = OnceLock::new();
    static RCS: OnceLock<Regex> = OnceLock::new();
    re(&UUID, r"^[\da-f]{8}-[\da-f]{4}-[\da-f]{4}-[\da-f]{4}-[\da-f]{12}").is_match(id) || re(&RCS, r"^[\w-]+-\d{10}").is_match(id)
}

const MIGRATION: &[(&str, &str)] = &[
    ("videoamica-vh.akamaihd", "amica"),
    ("media2-amica-it.akamaized", "amica"),
    ("corrierevam-vh.akamaihd", "corriere"),
    ("media2vam-corriere-it.akamaized", "corriere"),
    ("cormezzogiorno-vh.akamaihd", "corrieredelmezzogiorno"),
    ("media2vam-mezzogiorno-corriere-it.akamaized", "corrieredelmezzogiorno"),
    ("corveneto-vh.akamaihd", "corrieredelveneto"),
    ("media2vam-veneto-corriere-it.akamaized", "corrieredelveneto"),
    ("corbologna-vh.akamaihd", "corrieredibologna"),
    ("media2vam-bologna-corriere-it.akamaized", "corrieredibologna"),
    ("corfiorentino-vh.akamaihd", "corrierefiorentino"),
    ("media2vam-fiorentino-corriere-it.akamaized", "corrierefiorentino"),
    ("corinnovazione-vh.akamaihd", "corriereinnovazione"),
    ("media2-gazzanet-gazzetta-it.akamaized", "gazzanet"),
    ("videogazzanet-vh.akamaihd", "gazzanet"),
    ("videogazzaworld-vh.akamaihd", "gazzaworld"),
    ("gazzettavam-vh.akamaihd", "gazzetta"),
    ("media2vam-gazzetta-it.akamaized", "gazzetta"),
    ("videoiodonna-vh.akamaihd", "iodonna"),
    ("media2-leitv-it.akamaized", "leitv"),
    ("videoleitv-vh.akamaihd", "leitv"),
    ("videoliving-vh.akamaihd", "living"),
    ("media2-living-corriere-it.akamaized", "living"),
    ("media2-oggi-it.akamaized", "oggi"),
    ("videooggi-vh.akamaihd", "oggi"),
    ("media2-quimamme-it.akamaized", "quimamme"),
    ("quimamme-vh.akamaihd", "quimamme"),
    ("videorunning-vh.akamaihd", "running"),
    ("media2-style-corriere-it.akamaized", "style"),
    ("style-vh.akamaihd", "style"),
    ("videostyle-vh.akamaihd", "style"),
    ("media2-stylepiccoli-it.akamaized", "stylepiccoli"),
    ("stylepiccoli-vh.akamaihd", "stylepiccoli"),
    ("doveviaggi-vh.akamaihd", "viaggi"),
    ("media2-doveviaggi-it.akamaized", "viaggi"),
    ("media2-vivimilano-corriere-it.akamaized", "vivimilano"),
    ("vivimilano-vh.akamaihd", "vivimilano"),
    ("media2-youreporter-it.akamaized", "youreporter"),
];

/// The record's media files, rewritten as the site's player does (`VideoPlayerLoader.getVideoSrc`/`transformSrc`):
/// (kind, url, bitrate) with kind `m3u8`, `mp4` or `mp3`.
fn sources(video: &Value) -> Vec<(&'static str, String, Option<f64>)> {
    let profile = if video["mediaProfile"].is_object() { &video["mediaProfile"] } else { &video["legacy"]["mediaProfile"] };
    let geo = profile["geoblocking"].as_bool().unwrap_or(false);
    let mut out = Vec::new();
    for s in profile["mediaFile"].as_array().into_iter().flatten() {
        let (Some(mut url), Some(mime)) = (jstr(s, &["value"]), jstr(s, &["mimeType"])) else { continue };
        for (from, to) in [
            ("media2vam.corriere.it.edgesuite.net", "media2vam-corriere-it.akamaized.net"),
            ("media.youreporter.it.edgesuite.net", "media-youreporter-it.akamaized.net"),
            ("corrierepmd.corriere.it.edgesuite.net", "corrierepmd-corriere-it.akamaized.net"),
            ("media2vam-corriere-it.akamaized.net/fcs.quotidiani/vr/videos/", "video.corriere.it/vr360/videos/"),
            ("http://", "https://"),
        ] {
            url = url.replace(from, to);
        }
        let kind = match mime.to_ascii_lowercase().as_str() {
            "application/vnd.apple.mpegurl" | "application/x-mpegurl" => "m3u8",
            "audio/mpeg" | "audio/mp3" => "mp3",
            "video/mp4" => "mp4",
            _ => continue,
        };
        if kind == "m3u8" && url.contains("-vh.akamaihd") {
            static OLD: OnceLock<Regex> = OnceLock::new();
            if let Some(c) = re(&OLD, r"(?:https?:)?//([\w.\-]+)\.net/i(.+)$").captures(&url) {
                if let Some((_, site)) = MIGRATION.iter().find(|(h, _)| *h == &c[1]) {
                    url = format!("https://vod.rcsobjects.it/hls/{site}{}", &c[2]);
                }
            }
        }
        if geo || (kind == "m3u8" && url.contains("fcs.quotidiani_!")) {
            url = url.replace("vod.rcsobjects", "vod-it.rcsobjects");
        }
        if kind == "m3u8" && url.contains("vod") {
            url = url.replace(".csmil", ".urlset");
        }
        if kind == "mp3" {
            url = url.replace("media2vam-corriere-it.akamaized.net", "vod.rcsobjects.it/corriere");
        }
        out.push((kind, url, jnum(s, &["bitrate"])));
    }
    out
}

fn formats(video: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    for (kind, url, bitrate) in sources(video) {
        if out.iter().any(|f: &Format| f.url == url) {
            continue;
        }
        let f = match kind {
            "m3u8" => Format::hls("hls", &url),
            "mp3" => {
                let mut f = Format::http("https-mp3", &url, "mp3").audio_only("mp3");
                f.abr = bitrate;
                f
            }
            // The record's size and bitrate for these files are placeholders (the same for every rendition).
            _ => Format::http(&format!("https-mp4-{}", out.len()), &url, "mp4"),
        };
        out.push(f);
    }
    out
}

/// The record between `##start-video##` and `##end-video##`, or the page's `window.rcs_vp_video`.
fn video_record(html: &str) -> Option<Value> {
    if let Some((_, rest)) = html.split_once("##start-video##") {
        let body = rest.split("##end-video##").next().unwrap_or(rest);
        if let Ok(v) = serde_json::from_str::<Value>(body.trim()) {
            return Some(v);
        }
    }
    static VP: OnceLock<Regex> = OnceLock::new();
    json_after_re(html, re(&VP, r"window\.rcs_vp_video\s*=")).filter(|v| v.is_object())
}

/// An RCS player iframe in a page (`video.<site>/video-embed/<id>`), without its query.
fn embed_in(html: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let c = re(
        &RE,
        r#"(?:data-frame-src=|<iframe[^\n]+src=)["']((?:https?:)?//video\.(?:rcs|(?:corriere\w+\.)?corriere|(?:gazzanet\.)?gazzetta)\.it/video-embed/[^"'?#]+)"#,
    )
    .captures(html)?;
    Some(crate::extract::util::abs_url(&c[1]))
}

fn strip_tags(s: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    html_unescape(re(&RE, r"<[^>]+>").replace_all(s, "").trim())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let r = parse(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (mut cdn, mut id) = (r.cdn.clone(), r.id.clone());
    let mut display_id = None;
    let mut record = None;
    let mut page_html = String::new();
    if !is_record_id(&id) {
        let (_, html) = page(http, url, "RCS", &[]).await?;
        static PLAYER: OnceLock<Regex> = OnceLock::new();
        let player = re(&PLAYER, r#"(?s)<[a-z]+\b[^>]*\b(?:id|class)=["'][^"']*\bdivVideoPlayer\b[^"']*["'][^>]*>"#).find(&html).map(|m| attrs(m.as_str()));
        let cfg = player.and_then(|a| a.get("data-config").and_then(|c| serde_json::from_str::<Value>(c).ok()));
        if let Some(cfg) = cfg {
            if let Some(n) = jstr(&cfg, &["newspaper"]) {
                cdn = format!("{n}.it");
            }
            display_id = Some(id.clone());
            id = jstr(&cfg, &["uuid"]).unwrap_or(id);
        } else {
            static INC: OnceLock<Regex> = OnceLock::new();
            let inc = re(&INC, r#"url\s*=\s*["']((?:https?:)?//video\.rcs\.it/fragment-includes/video-includes/[^"']+?\.json)["'];"#);
            if let Some(c) = inc.captures(&html) {
                if let Ok(v) = http.get_json(&crate::extract::util::abs_url(&c[1]), &[]).await {
                    display_id = Some(id.clone());
                    id = jstr(&v, &["id"]).unwrap_or(id);
                    record = Some(v);
                }
            }
            if record.is_none() {
                record = video_record(&html);
                if let Some(v) = &record {
                    display_id = Some(id.clone());
                    id = jstr(v, &["id"]).unwrap_or(id);
                }
            }
        }
        page_html = html;
    }
    if record.is_none() && (is_record_id(&id) || display_id.is_some()) {
        let json_url = format!("https://video.{cdn}/video-json/{id}");
        if let Ok((_, html)) = http.get_text(&json_url, &[]).await {
            record = video_record(&html);
            if record.is_none() {
                if let Some(e) = embed_in(&html) {
                    return Ok(Extracted::Url { url: e });
                }
            }
        }
    }
    let is_embed = raw_host(url).starts_with("video.") && path_parts(url).first().map(String::as_str) == Some("video-embed");
    if record.is_none() && is_embed {
        let (_, html) = page(http, url, "RCS", &[]).await?;
        record = video_record(&html);
    }
    if record.is_none() {
        if let Some(e) = embed_in(&page_html) {
            return Ok(Extracted::Url { url: e });
        }
    }
    let v = record.ok_or_else(|| ExtractError::unavailable("RCS: no video data on this page"))?;
    let fmts = formats(&v);
    if fmts.is_empty() {
        let dm = &v["videoProvider"];
        if jstr(dm, &["name"]).is_some_and(|n| n.eq_ignore_ascii_case("dailymotion")) {
            if let Some(x) = jstr(dm, &["privateId"]).or_else(|| jstr(dm, &["dmId"])) {
                return Ok(Extracted::Url { url: format!("https://www.dailymotion.com/video/{x}") });
            }
        }
        return Err(ExtractError::unavailable("RCS: this video has no playable files"));
    }
    let id = jstr(&v, &["id"]).unwrap_or(id);
    let description = jstr(&v, &["description"])
        .filter(|d| !d.trim().is_empty())
        .or_else(|| jstr(&v, &["htmlDescription"]).map(|d| strip_tags(&d)).filter(|d| !d.is_empty()))
        .or_else(|| meta(&page_html, &["description"]));
    let thumb = v["thumbnails"]["image"].as_array().and_then(|a| a.iter().filter_map(|i| jstr(i, &["value"])).last());
    let _ = display_id;
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(&v, &["title"]).map(|t| html_unescape(&t)).unwrap_or_else(|| id.clone()),
        extractor: "rcs".into(),
        webpage_url: url.to_string(),
        description,
        uploader: jstr(&v, &["provider"]).filter(|p| !p.is_empty()).or(Some(cdn)),
        duration: jstr(&v, &["duration"]).and_then(|d| parse_duration(&d)).filter(|d| *d > 0.0),
        thumbnail: thumb,
        formats: fmts,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(u: &str) -> Option<(String, String)> {
        parse(u).map(|r| (r.cdn, r.id))
    }

    #[test]
    fn urls() {
        assert_eq!(p("https://video.rcs.it/video-embed/iodonna-0001585037"), Some(("rcs.it".into(), "iodonna-0001585037".into())));
        assert_eq!(p("https://video.gazzanet.gazzetta.it/video-embed/gazzanet-mo05-0000260789").unwrap().0, "gazzanet.gazzetta.it");
        assert_eq!(p("https://video.gazzetta.it/video-embed/49612410-00ca-11eb-bcd8-30d4253e0140").unwrap().1, "49612410-00ca-11eb-bcd8-30d4253e0140");
        assert_eq!(
            p("https://video.corriere.it/sport/formula-1/vettel-guida-ferrari-sf90-mugello-suo-fianco-c-elecrerc-bendato-video-esilarante/b727632a-f9d0-11ea-91b0-38d50a849abb"),
            Some(("corriere.it".into(), "b727632a-f9d0-11ea-91b0-38d50a849abb".into()))
        );
        assert_eq!(
            p("https://viaggi.corriere.it/video/norvegia-il-nuovo-ponte-spettacolare-sopra-la-cascata-di-voringsfossen/").unwrap().1,
            "norvegia-il-nuovo-ponte-spettacolare-sopra-la-cascata-di-voringsfossen"
        );
        assert!(p("https://video.corriere.it/video-360/metro-copenaghen-tutta-italiana/a248a7f0-e2db-11e9-9830-af2de6b1f945").is_some());
        assert_eq!(p("https://www.leitv.it/benessere/mal-di-testa/"), Some(("leitv.it".into(), "mal-di-testa".into())));
        assert_eq!(p("https://www.youreporter.it/fiume-sesia-3-ottobre-2020/").unwrap().1, "fiume-sesia-3-ottobre-2020");
        assert!(p("https://www.amica.it/video-post/saint-omer-al-cinema-il-film-leone-dargento-che-ribalta-gli-stereotipi/").is_some());
        assert!(p("https://www.corriere.it/esteri/x/y").is_none());
        assert!(p("https://video.corriere.it/").is_none());
        assert!(p("https://www.amica.it/a/b/c/").is_none());
        assert!(is_record_id("b727632a-f9d0-11ea-91b0-38d50a849abb"));
        assert!(is_record_id("iodonna-0001585037"));
        assert!(!is_record_id("mal-di-testa"));
    }

    #[test]
    fn record_and_sources() {
        let html = r#"x ##start-video##{"id":"abc","title":"T","provider":"Corriere Tv","duration":"00:00:59","mediaProfile":{"geoblocking":false,"mediaFile":[
            {"value":"http://vod.rcsobjects.it/corriere/a_900k.mp4","mimeType":"video/mp4","bitrate":1500},
            {"value":"https://vod.rcsobjects.it/a.urlset/manifest.f4m","mimeType":"application/f4m"},
            {"value":"https://vod.rcsobjects.it/hls/corriere/a.csmil/master.m3u8","mimeType":"application/vnd.apple.mpegurl"},
            {"value":"https://corrierevam-vh.akamaihd.net/i/x/y.mp4/master.m3u8","mimeType":"application/x-mpegURL"},
            {"value":"https://media2vam-corriere-it.akamaized.net/a.mp3","mimeType":"audio/mpeg","bitrate":128}]}}##end-video## y"#;
        let v = video_record(html).unwrap();
        let s = sources(&v);
        assert_eq!(s.len(), 4);
        assert_eq!(s[0].1, "https://vod.rcsobjects.it/corriere/a_900k.mp4");
        assert_eq!(s[1].1, "https://vod.rcsobjects.it/hls/corriere/a.urlset/master.m3u8");
        assert_eq!(s[2].1, "https://vod.rcsobjects.it/hls/corriere/x/y.mp4/master.m3u8");
        assert_eq!(s[3].1, "https://vod.rcsobjects.it/corriere/a.mp3");
        let f = formats(&v);
        assert_eq!(f.last().unwrap().ext, "mp3");
        assert!(f.last().unwrap().is_audio_only());
        let legacy = video_record(r#"<script>window.rcs_vp_video = {"id":"x","legacy":{"mediaProfile":{"mediaFile":[{"value":"https://a/b.m3u8","mimeType":"application/vnd.apple.mpegurl"}]}}};</script>"#).unwrap();
        assert_eq!(formats(&legacy).len(), 1);
        assert_eq!(
            embed_in(r#"<iframe width="1" src="//video.corriere.it/video-embed/abc-0000000001?x=1"></iframe>"#).as_deref(),
            Some("https://video.corriere.it/video-embed/abc-0000000001")
        );
    }
}
