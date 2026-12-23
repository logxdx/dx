//! GEDI's newspaper video sites (`video.repubblica.it`, `video.lastampa.it`, `video.huffingtonpost.it`, the
//! `*.gelocal.it` local papers, ...): `video.<paper>.it/<section>/<slug>/<n>/<id>` links (and `/embed/` ones). The old
//! player sets its files with `PlayerFactory.setParam('format', ...)`; the pages these links now redirect to list them
//! in a `videoSrc` JSON string and the JSON-LD `VideoObject`. Both are read.

use crate::extract::util::{host, html_unescape, jstr, json_ld, meta, parse_duration, path_parts, unix_from_iso, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

const PAPERS: &[&str] = &["repubblica", "espresso.repubblica", "lastampa", "ilsecoloxix", "huffingtonpost"];
const GELOCAL: &[&str] = &[
    "iltirreno",
    "messaggeroveneto",
    "ilpiccolo",
    "gazzettadimantova",
    "mattinopadova",
    "laprovinciapavese",
    "tribunatreviso",
    "nuovavenezia",
    "gazzettadimodena",
    "lanuovaferrara",
    "corrierealpi",
    "lasentinella",
];

/// The video id (the last number of the path, which has 3 to 5 segments).
fn video_id(url: &str) -> Option<String> {
    // `host()` keeps the `video.` label.
    let h = host(url);
    let site = h.strip_prefix("video.")?.strip_suffix(".it")?;
    let ok = PAPERS.contains(&site) || site.strip_suffix(".gelocal").is_some_and(|p| GELOCAL.contains(&p));
    if !ok {
        return None;
    }
    // Some embed links glue `&width=...` onto the path instead of a query.
    let path = url::Url::parse(url).ok()?.path().to_string();
    let path = path.split('&').next().unwrap_or(&path);
    let p: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if !(3..=5).contains(&p.len()) {
        return None;
    }
    let last = *p.last()?;
    (last.chars().all(|c| c.is_ascii_digit())).then(|| last.to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// The old player's `PlayerFactory.setParam('<type>', '<name>', '<value>')` calls.
fn player_params(html: &str) -> Vec<(String, String, String)> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"PlayerFactory\.setParam\('(format|param)',\s*'([^']+)',\s*'([^']+)'\);").unwrap());
    re.captures_iter(html).map(|c| (c[1].to_string(), c[2].to_string(), c[3].to_string())).collect()
}

/// An MP4 / MP3 file's format, sized from its name (`-video-rrtv-<kbit/s>-`, `-mp3-audio-<kbit/s>`).
fn file_format(id: &str, u: &str) -> Format {
    static V: OnceLock<Regex> = OnceLock::new();
    static A: OnceLock<Regex> = OnceLock::new();
    let ext = url_ext(u).unwrap_or_else(|| "mp4".into());
    if ext == "mp3" {
        let abr = A.get_or_init(|| Regex::new(r"-mp3-audio-(\d+)").unwrap()).captures(u).and_then(|c| c[1].parse::<f64>().ok());
        let mut f = Format::http(id, u, "mp3").audio_only("mp3");
        f.abr = abr;
        f.tbr = abr;
        return f;
    }
    let mut f = Format::http(id, u, &ext);
    f.tbr = V.get_or_init(|| Regex::new(r"-video-rrtv-(\d+)").unwrap()).captures(u).and_then(|c| c[1].parse::<f64>().ok());
    f
}

/// Formats from the old player's parameters, plus (duration, thumbnail).
fn param_formats(params: &[(String, String, String)]) -> (Vec<Format>, Option<f64>, Option<String>) {
    static RRTV: OnceLock<Regex> = OnceLock::new();
    let rrtv = RRTV.get_or_init(|| Regex::new(r"^video-rrtv-(\d+)(?:-(\d+))?$").unwrap());
    let (mut formats, mut duration, mut thumb): (Vec<Format>, _, _) = (Vec::new(), None, None);
    for (t, n, v) in params {
        if t == "param" {
            match n.as_str() {
                "image_full" | "image" => thumb = Some(v.clone()),
                "videoDuration" => duration = v.parse().ok(),
                _ => {}
            }
            continue;
        }
        if matches!(n.as_str(), "video-hds-vod-ec" | "video-hls-vod-ec" | "video-viralize" | "video-youtube-pfp") || formats.iter().any(|f| f.url == *v) {
            continue;
        }
        if n.ends_with("-vod-ak") {
            // Akamai HD/HLS pairs: the HLS one plays as is.
            if v.contains(".m3u8") {
                formats.push(Format::hls(n, v));
            }
            continue;
        }
        if url_ext(v).as_deref() == Some("m3u8") {
            formats.push(Format::hls(n, v));
            continue;
        }
        let mut f = file_format(n, v);
        if let Some(c) = rrtv.captures(n) {
            f.height = c[1].parse().ok();
            if let Some(b) = c.get(2) {
                f.tbr = b.as_str().parse().ok();
            }
        }
        formats.push(f);
    }
    (formats, duration, thumb)
}

/// Formats from the newer page's `videoSrc: '[{"src": ...}]'` list.
fn video_src_formats(html: &str) -> Vec<Format> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"videoSrc:\s*'(\[[^']*\])'").unwrap());
    let Some(list) = re.captures(html).and_then(|c| serde_json::from_str::<Value>(&c[1]).ok()) else { return Vec::new() };
    let mut out: Vec<Format> = Vec::new();
    for s in list.as_array().into_iter().flatten() {
        let Some(u) = jstr(s, &["src"]).filter(|u| u.starts_with("http")) else { continue };
        if out.iter().any(|f| f.url == u) {
            continue;
        }
        if u.contains(".m3u8") {
            out.push(Format::hls("hls", &u));
        } else {
            let id = format!("http-{}", out.len());
            out.push(file_format(&id, &u));
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page_url, html) = http.get_text(url, &[]).await?;
    let (mut formats, mut duration, mut thumb) = param_formats(&player_params(&html));
    if formats.is_empty() {
        formats = video_src_formats(&html);
    }
    let ld = json_ld(&html).into_iter().find(|v| jstr(v, &["@type"]).as_deref() == Some("VideoObject")).unwrap_or(Value::Null);
    if formats.is_empty() {
        if let Some(u) = jstr(&ld, &["contentUrl"]).filter(|u| u.starts_with("http")) {
            formats.push(file_format("http", &u));
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("GEDI: no video on this page"));
    }
    duration = duration.or_else(|| jstr(&ld, &["duration"]).and_then(|d| parse_duration(&d)));
    thumb = thumb.or_else(|| meta(&html, &["og:image"])).or_else(|| jstr(&ld, &["thumbnailUrl"]));
    let ts = jstr(&ld, &["uploadDate"]).and_then(|d| unix_from_iso(&d));
    let title = meta(&html, &["twitter:title", "og:title"]).or_else(|| jstr(&ld, &["name"])).ok_or_else(|| ExtractError::parse("GEDI: no title"))?;
    Ok(Extracted::Video(Media {
        id,
        title: html_unescape(&title),
        extractor: "GediDigital".into(),
        webpage_url: page_url,
        description: meta(&html, &["twitter:description", "og:description", "description"]),
        duration,
        timestamp: ts,
        upload_date: ts.map(crate::extract::util::date_from_unix),
        thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), width: None, height: None }).collect(),
        thumbnail: thumb,
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(video_id("https://video.lastampa.it/politica/il-paradosso-delle-regionali-la-lega-vince-ma-sembra-aver-perso/121559/121683").as_deref(), Some("121683"));
        assert_eq!(video_id("https://video.huffingtonpost.it/embed/politica/cotticelli-non-so-cosa-mi-sia-successo-sto-cercando-di-capire-se-ho-avuto-un-malore/29312/29276?responsive=true&el=video971040871621586700").as_deref(), Some("29276"));
        assert_eq!(video_id("https://video.espresso.repubblica.it/embed/tutti-i-video/01-ted-villa/14772/14870&width=640&height=360").as_deref(), Some("14870"));
        assert_eq!(video_id("https://video.espresso.repubblica.it/tutti-i-video/01-ted-villa/14772").as_deref(), Some("14772"));
        assert_eq!(video_id("https://video.iltirreno.gelocal.it/sport/dentro-la-notizia-ferrari-cosa-succede-a-maranello/141059/142723").as_deref(), Some("142723"));
        assert_eq!(video_id("https://video.ilpiccolo.gelocal.it/dossier/big-john/dinosauro-big-john-al-via-le-visite-guidate-a-trieste/135226/135751").as_deref(), Some("135751"));
        assert_eq!(video_id("https://video.corriere.it/a/b/1"), None);
        assert_eq!(video_id("https://www.lastampa.it/politica/2020/09/22/video/x-375544/"), None);
    }

    #[test]
    fn players() {
        let html = "PlayerFactory.setParam('format', 'video-rrtv-720-1200', 'https://m/a-video-rrtv-1200-x.mp4');\
            PlayerFactory.setParam('format', 'video-hls-vod-ec', 'https://m/b.m3u8');\
            PlayerFactory.setParam('format', 'audio-mp3', 'https://m/c-mp3-audio-128.mp3');\
            PlayerFactory.setParam('param', 'videoDuration', '125');\
            PlayerFactory.setParam('param', 'image_full', 'https://m/i.jpg');";
        let (f, d, t) = param_formats(&player_params(html));
        assert_eq!(f.len(), 2);
        assert_eq!((f[0].height, f[0].tbr), (Some(720), Some(1200.0)));
        assert!(f[1].is_audio_only());
        assert_eq!(f[1].abr, Some(128.0));
        assert_eq!((d, t.as_deref()), (Some(125.0), Some("https://m/i.jpg")));
        let html = r#"videoSrc: '[{"src": "https://m/7-video-rrtv-1200-s.mp4", "type": "video/mp4"}, {"src": "https://m/7-video-rrtv-650-s.mp4", "type": "video/mp4"}]'"#;
        let f = video_src_formats(html);
        assert_eq!(f.iter().map(|f| f.tbr).collect::<Vec<_>>(), vec![Some(1200.0), Some(650.0)]);
    }
}
