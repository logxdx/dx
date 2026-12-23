//! Deutscher Bundestag media library (yt-dlp's Bundestag): `dbtg.tv/cvid/<id>`, `dbtg.tv/fvid/<id>` and
//! `bundestag.de/mediathek?videoid=<id>`. The parliament TV CDN's HLS playlist for the id, plus the MP4/MP3 files of
//! the player's share data (`shareData.json`). The title comes from the media library's overlay, or (since the site
//! was redesigned) from its video page.

use super::common::{clean_html, get_status, json, re};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

const SITE: &str = "Bundestag";
const INSTANCE: &str = "https://cldf-wzw-od.r53.cdn.tv1.eu/13014bundestagod/_definst_/13014bundestag/ondemand/3777parlamentsfernsehen/archiv/app144277506/145293313/{0}/{0}_playlist.smil/playlist.m3u8";
const SHARE: &str = "https://webtv.bundestag.de/player/macros/_x_s-144277506/shareData.json?contentId=";

fn video_id(url: &str) -> Option<String> {
    static A: OnceLock<regex::Regex> = OnceLock::new();
    static B: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&A, r"^https?://dbtg\.tv/[cf]vid/(\d+)")
        .captures(url)
        .or_else(|| re(&B, r"^https?://www\.bundestag\.de/mediathek/?\?(?:[^#]+&)?videoid=(\d+)").captures(url))?;
    Some(c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// The download and audio files of the share data.
fn share_formats(share: &Value) -> Vec<Format> {
    static AUDIO: OnceLock<regex::Regex> = OnceLock::new();
    static VIDEO: OnceLock<regex::Regex> = OnceLock::new();
    let Some(obj) = share.as_object() else { return Vec::new() };
    let mut out = Vec::new();
    for (name, v) in obj {
        let Some(u) = v.as_str().filter(|u| u.starts_with("http")) else { continue };
        if name.starts_with("audio") {
            let c = re(&AUDIO, r"/\d+_(\w+)_(\d+)kb_(\w+)_\w+_\d+\.(\w+)").captures(u);
            let ext = c.as_ref().map(|c| c[4].to_string()).unwrap_or_else(|| "mp3".into());
            let mut f = Format::http(name, u, &ext).audio_only(c.as_ref().map(|c| &c[1]).unwrap_or("mp3"));
            f.abr = c.as_ref().and_then(|c| c[2].parse().ok());
            out.push(f);
        } else if name.starts_with("download") && is_subtitle(u) {
            // `downloadUrlSRT`: the captions, see `share_subtitles` (yt-dlp lists it as a video format).
            continue;
        } else if name.starts_with("download") {
            let c = re(&VIDEO, r"/\d+_(\w+)_(\w+)_(\w+)_(\d+)kb_\w+_\w+_\d+\.(\w+)").captures(u);
            let ext = c.as_ref().map(|c| c[5].to_string()).unwrap_or_else(|| "mp4".into());
            let mut f = Format::http(name, u, &ext);
            if let Some(c) = &c {
                f.vcodec = Some(c[1].to_string());
                f.width = c[2].parse().ok();
                f.height = c[3].parse().ok();
                f.tbr = c[4].parse().ok();
            }
            out.push(f);
        }
    }
    out
}

fn is_subtitle(u: &str) -> bool {
    matches!(crate::extract::util::url_ext(u).as_deref(), Some("srt" | "vtt"))
}

/// The captions file of the share data (German).
fn share_subtitles(share: &Value) -> BTreeMap<String, Vec<Subtitle>> {
    let mut out = BTreeMap::new();
    for (name, v) in share.as_object().into_iter().flatten() {
        if let Some(u) = v.as_str().filter(|u| u.starts_with("http") && name.starts_with("download") && is_subtitle(u)) {
            let ext = crate::extract::util::url_ext(u).unwrap_or_else(|| "srt".into());
            out.entry("de".to_string()).or_insert_with(Vec::new).push(Subtitle { url: u.to_string(), ext, name: None });
        }
    }
    out
}

/// Title and description from the media library's overlay (`<h3>` without its date `<span>`, then the first `<p>`).
fn overlay_meta(html: &str) -> (Option<String>, Option<String>) {
    static H3: OnceLock<regex::Regex> = OnceLock::new();
    static P: OnceLock<regex::Regex> = OnceLock::new();
    static SPAN: OnceLock<regex::Regex> = OnceLock::new();
    let title = re(&H3, r"(?is)<h3\b[^>]*>(.*?)</h3>")
        .captures(html)
        .map(|c| clean_html(&re(&SPAN, r"<span[^>]*>[^<]+</span>").replace_all(&c[1], "")))
        .filter(|t| !t.is_empty());
    let desc = re(&P, r"(?is)<p\b[^>]*>(.*?)</p>").captures(html).map(|c| clean_html(&c[1])).filter(|t| !t.is_empty());
    (title, desc)
}

/// Title and description from the redesigned video page (`<h1>` without its date line, the debate's subject).
fn video_page_meta(html: &str) -> (Option<String>, Option<String>) {
    static H1: OnceLock<regex::Regex> = OnceLock::new();
    static SPAN: OnceLock<regex::Regex> = OnceLock::new();
    static SUBJ: OnceLock<regex::Regex> = OnceLock::new();
    let title = re(&H1, r#"(?is)<h1\b[^>]*class="[^"]*bt-artikel__title[^"]*"[^>]*>(.*?)</h1>"#)
        .captures(html)
        .map(|c| clean_html(&re(&SPAN, r"(?s)<span[^>]*>[^<]*</span>").replace_all(&c[1], "")))
        .filter(|t| !t.is_empty() && !t.contains("404"));
    let desc = re(&SUBJ, r"(?is)<h2>\s*Gegenstand der Debatte\s*</h2>\s*<p\b[^>]*>(.*?)</p>").captures(html).map(|c| clean_html(&c[1])).filter(|t| !t.is_empty());
    (title, desc)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let mut formats = Vec::new();
    let m3u8 = INSTANCE.replace("{0}", &id);
    let (status, _, _) = get_status(http, &m3u8, &[]).await?;
    match status {
        200..=299 => formats.push(Format::hls("instance", &m3u8)),
        404 => return Err(ExtractError::unavailable(format!("{SITE}: could not find video id {id}"))),
        _ => {}
    }
    let mut subtitles = BTreeMap::new();
    if let Ok(share) = json(http, &format!("{SHARE}{id}"), SITE, &[]).await {
        if share["status"]["code"].as_i64() == Some(1) {
            formats.extend(share_formats(&share));
            subtitles = share_subtitles(&share);
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable(format!("{SITE}: could not find suitable formats")));
    }
    let mut meta = (None, None);
    if let Ok((200, _, html)) = get_status(http, &format!("https://www.bundestag.de/mediathekoverlay?videoid={id}&view=main"), &[]).await {
        meta = overlay_meta(&html);
    }
    if meta.0.is_none() {
        if let Ok((200, _, html)) = get_status(http, &format!("https://www.bundestag.de/mediathek/video?videoid={id}"), &[]).await {
            meta = video_page_meta(&html);
        }
    }
    Ok(Extracted::Video(Media {
        title: meta.0.unwrap_or_else(|| format!("Bundestag video {id}")),
        description: meta.1,
        id,
        extractor: "Bundestag".into(),
        webpage_url: url.to_string(),
        formats,
        subtitles,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(video_id("https://dbtg.tv/cvid/7605304").as_deref(), Some("7605304"));
        assert_eq!(video_id("http://dbtg.tv/fvid/3594346").as_deref(), Some("3594346"));
        assert_eq!(video_id("https://www.bundestag.de/mediathek?videoid=7602120&url=L21lZGlhdGhla292ZXJsYXk=&mod=mediathek").as_deref(), Some("7602120"));
        assert_eq!(
            video_id("https://www.bundestag.de/mediathek?videoid=7604941#url=L21lZGlhdGhla292ZXJsYXk/dmlkZW9pZD03NjA0OTQx&mod=mediathek").as_deref(),
            Some("7604941")
        );
        assert_eq!(video_id("https://www.bundestag.de/mediathek"), None);
    }

    #[test]
    fn share_and_meta() {
        let share = serde_json::json!({"status":{"code":1},
            "audioUrlStereo":"https://cldf-od.r53.cdn.tv1.eu/1000153copo/ondemand/app144277506/145293313/7605304/7605304_mp3_128kb_stereo_de_128.mp3?fdl=1",
            "audioUrlMono":"",
            "downloadUrlSRT":"https://cldf-od.r53.cdn.tv1.eu/1000153copo/ondemand/app144277506/145293313/7605304/7605304.srt",
            "downloadUrlHigh":"https://cldf-od.r53.cdn.tv1.eu/1000153copo/ondemand/app144277506/145293313/7605304/7605304_h264_1280_720_3000kb_baseline_de_3000.mp4?fdl=1",
            "title":"x"});
        let f = share_formats(&share);
        assert_eq!(f.len(), 2);
        assert_eq!(share_subtitles(&share)["de"][0].ext, "srt");
        let a =f.iter().find(|f| f.format_id == "audioUrlStereo").unwrap();
        assert_eq!((a.ext.as_str(), a.acodec.as_deref(), a.abr), ("mp3", Some("mp3"), Some(128.0)));
        let v = f.iter().find(|f| f.format_id == "downloadUrlHigh").unwrap();
        assert_eq!((v.width, v.height, v.tbr, v.vcodec.as_deref()), (Some(1280), Some(720), Some(3000.0), Some("h264")));
        let (t, d) = overlay_meta(r#"<h3><span class="date">15.12.2023</span>145. Sitzung vom 15.12.2023, TOP 24 Barrierefreiheit</h3><p>Beratung</p>"#);
        assert_eq!(t.as_deref(), Some("145. Sitzung vom 15.12.2023, TOP 24 Barrierefreiheit"));
        assert_eq!(d.as_deref(), Some("Beratung"));
        let (t, d) = video_page_meta("<h1 class=\"bt-artikel__title\">\n<span class=\"m-videos__roofline\">\n15. Dezember 2023 </span>\n145. Sitzung vom 15.12.2023, TOP 24: Barrierefreiheit </h1><h2>Gegenstand der Debatte</h2> <p>a) Beratung<br/>b) mehr</p>");
        assert_eq!(t.as_deref(), Some("145. Sitzung vom 15.12.2023, TOP 24: Barrierefreiheit"));
        assert_eq!(d.as_deref(), Some("a) Beratung\nb) mehr"));
    }
}
