//! bpb.de, the Bundeszentrale für politische Bildung (`bpb.de/.../<id>/<slug>/`): the page's `<bpb-player>` lists
//! its MP4 (AV1 and H.264) or MP3 sources; the title, series, authors and date come from the page.

use super::common::{attrs, clean_html, page, re};
use crate::extract::util::{date_from_iso, json_ld, jstr, meta, mime_ext, url_join};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use std::sync::OnceLock;

fn video_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"^https?://(?:www\.|m\.)?bpb\.de/(?:[^/?#]+/)*(\d+)(?:[/?#]|$)").captures(url)?;
    Some(c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// (title, series) from the `opening-header__title` heading.
fn header(html: &str) -> (Option<String>, Option<String>) {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let Some(c) = re(&RE, r#"(?s)<h\d[^>]*class="[^"]*opening-header__title[^"]*"[^>]*>([^<]*)(?:<[^>]+>([^<]*))?"#).captures(html) else {
        return (None, None);
    };
    let clean = |s: Option<regex::Match>| s.map(|m| clean_html(m.as_str())).filter(|s| !s.is_empty());
    (clean(c.get(1)), clean(c.get(2)))
}

/// The `<bpb-player>` sources: (src, type, label).
fn sources(html: &str) -> (Vec<(String, String, Option<String>)>, Option<String>) {
    static TAG: OnceLock<regex::Regex> = OnceLock::new();
    static SRC: OnceLock<regex::Regex> = OnceLock::new();
    let Some(tag) = re(&TAG, r#"(?s)<bpb-player(?:"[^"]*"|[^>])*>"#).find(html) else { return (Vec::new(), None) };
    let a = attrs(tag.as_str());
    let list = a.get(":sources").cloned().unwrap_or_default();
    let out = re(&SRC, r#"\{\s*src\s*:\s*['"]([^'"]+)['"]\s*(?:,\s*type\s*:\s*['"]([^'"]*)['"])?\s*(?:,\s*label\s*:\s*['"]([^'"]*)['"])?"#)
        .captures_iter(&list)
        .map(|c| (c[1].to_string(), c.get(2).map(|m| m.as_str().to_string()).unwrap_or_default(), c.get(3).map(|m| m.as_str().to_string())))
        .collect();
    (out, a.get("poster").cloned())
}

fn format(src: &str, ty: &str, label: Option<&str>) -> Option<Format> {
    if !src.starts_with("http") {
        return None;
    }
    let mime = ty.split(';').next().unwrap_or("").trim();
    let ext = mime_ext(mime).unwrap_or(if mime.starts_with("audio") { "mp3" } else { "mp4" });
    static NOTE: OnceLock<regex::Regex> = OnceLock::new();
    let note = re(&NOTE, r"[_-]([a-z]+)\.[\da-z]+(?:$|\?)").captures(src).map(|c| c[1].to_string());
    let stem = src.rsplit('/').next().unwrap_or(src).split(['.', '?']).next().unwrap_or("");
    let id = if stem.is_empty() { [Some(ext.to_string()), note.clone()].into_iter().flatten().collect::<Vec<_>>().join("-") } else { stem.to_string() };
    let mut f = Format::http(&id, src, ext);
    f.format_note = note.clone();
    f.preference = Some(if note.as_deref() == Some("high") { 10 } else { 0 });
    if !ty.starts_with("video") {
        f = f.audio_only(if ext == "mp3" { "mp3" } else { "aac" });
    } else if let Some(codecs) = ty.split("codecs=").nth(1) {
        f.vcodec = Some(codecs.trim_matches(['"', '\'', ' ']).to_string());
    }
    f.height = label.and_then(|l| l.trim_end_matches(['p', 'P']).parse().ok());
    Some(f)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (final_url, html) = page(http, url, "bpb").await?;
    let (srcs, poster) = sources(&html);
    let formats: Vec<Format> = srcs.iter().filter_map(|(s, t, l)| format(s, t, l.as_deref())).collect();
    if formats.is_empty() {
        return Err(ExtractError::unavailable("bpb: no video or audio on this page"));
    }
    let (title, series) = header(&html);
    let tags: Vec<String> = json_ld(&html)
        .iter()
        .filter_map(|v| jstr(v, &["keywords"]))
        .flat_map(|k| k.split(',').map(|s| s.trim().to_string()).collect::<Vec<_>>())
        .filter(|s| !s.is_empty())
        .collect();
    static INTRO: OnceLock<regex::Regex> = OnceLock::new();
    let intro = re(&INTRO, r#"(?s)<div[^>]+class="[^"]*opening-intro[^"]*"[^>]*>(.*?)</div>"#).captures(&html).map(|c| clean_html(&c[1])).filter(|s| !s.is_empty());
    Ok(Extracted::Video(Media {
        id,
        title: title.or_else(|| meta(&html, &["og:title"])).unwrap_or_else(|| "bpb".into()),
        extractor: "Bpb".into(),
        webpage_url: url.to_string(),
        description: intro.or_else(|| meta(&html, &["og:description", "description"])),
        uploader: meta(&html, &["publisher"]),
        channel: series,
        upload_date: meta(&html, &["date"]).and_then(|d| date_from_iso(&d)),
        thumbnail: poster.map(|p| url_join(&final_url, &p)),
        tags,
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_player() {
        assert_eq!(video_id("http://www.bpb.de/mediathek/297/joachim-gauck-zu-1989-und-die-erinnerung-an-die-ddr").as_deref(), Some("297"));
        assert_eq!(video_id("https://www.bpb.de/mediathek/video/522184/krieg-flucht-und-falschmeldungen-wirstattdesinformation-2/").as_deref(), Some("522184"));
        assert_eq!(video_id("https://www.bpb.de/517806/die-weltanschauung-der-neuen-rechten/").as_deref(), Some("517806"));
        assert_eq!(video_id("https://m.bpb.de/mediathek/audio/315813/folge-1-eine-einfuehrung/").as_deref(), Some("315813"));
        assert!(!matches("https://www.bpb.de/mediathek/"));
        let html = r#"<h2 class="opening-header__title">Krieg <span class="opening-header__subtitle">NUK </span></h2>
<bpb-player :sources="[ {src:'https://mediathek.bpb.de/video/1/522184/mp4-av1-high.mp4', type: 'video/mp4; codecs=av01.0.09M.08', label: '1080p' } ,{src:'https://mediathek.bpb.de/video/1/522184/mp4-h264-low.mp4', type: 'video/mp4', label: '720p' } ]" poster="/cache/images/4/522184_teaser.png?DD6E5">"#;
        assert_eq!(header(html), (Some("Krieg".into()), Some("NUK".into())));
        let (s, poster) = sources(html);
        assert_eq!(s.len(), 2);
        assert_eq!(poster.as_deref(), Some("/cache/images/4/522184_teaser.png?DD6E5"));
        let f = format(&s[0].0, &s[0].1, s[0].2.as_deref()).unwrap();
        assert_eq!(f.format_id, "mp4-av1-high");
        assert_eq!(f.height, Some(1080));
        assert_eq!(f.vcodec.as_deref(), Some("av01.0.09M.08"));
        assert_eq!(f.preference, Some(10));
        let a = format("https://x/a-high.mp3", "audio/mpeg", None).unwrap();
        assert!(a.is_audio_only());
        assert_eq!(a.ext, "mp3");
    }
}
