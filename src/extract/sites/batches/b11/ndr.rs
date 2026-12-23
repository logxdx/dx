//! NDR and N-JOY (`ndr.de/...,<id>.html`, the player pages `.../<id>-player.html` / `<id>~player.html`, and the
//! same on `n-joy.de`): the ARD player embedded in the page (`data-component="ardpl"`), whose media collection lists
//! the MP4 renditions, the HLS ladder and the subtitles. The retired `<id>-ppjson.json` player API is still tried
//! for `ndr:<id>` links and pages without an embedded player. Programmes cleared only for Germany answer
//! GEO_BLOCKED from elsewhere.

use super::common::{ard_players_result, search};
use crate::extract::util::{abs_url, host, jnum, jstr, meta, path_parts, url_ext, url_join};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle, Thumbnail};
use regex::Regex;
use std::collections::BTreeMap;

#[derive(Debug, PartialEq)]
enum Kind {
    /// An article or video page: (display id, NDR id).
    Page(String, String),
    /// A player page (`<id>-player.html`, `<id>-externalPlayer.html`, N-JOY's `<id>-player_...html`).
    Embed(String),
    /// `ndr:<id>` / `ndr.de/<id>-ppjson.json`.
    PpJson(String),
}

fn kind(url: &str) -> Option<Kind> {
    if let Some(id) = url.strip_prefix("ndr:") {
        return (!id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric())).then(|| Kind::PpJson(id.to_string()));
    }
    let h = host(url);
    let njoy = h == "n-joy.de";
    if !njoy && h != "ndr.de" && !h.ends_with(".ndr.de") {
        return None;
    }
    let last = path_parts(url).pop()?;
    if let Some(id) = last.strip_suffix("-ppjson.json") {
        return Some(Kind::PpJson(id.to_string()));
    }
    let stem = last.strip_suffix(".html")?;
    let embed = Regex::new(r"^([\da-z]+)(?:-(?:ard)?player|-externalPlayer|~player)(?:_[^/]+)?$").unwrap();
    if let Some(c) = embed.captures(stem) {
        // N-JOY's player pages carry a `_image-..._theme-n-joy` suffix; NDR's don't.
        if njoy || !stem.contains('_') {
            return Some(Kind::Embed(c[1].to_string()));
        }
    }
    match stem.rsplit_once(',') {
        Some((display, id)) if !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') => {
            Some(Kind::Page(display.to_string(), id.to_string()))
        }
        // N-JOY pages without a display part (`morningshow209.html`).
        None if njoy && !stem.is_empty() && stem.chars().all(|c| c.is_ascii_alphanumeric()) && stem.chars().any(|c| c.is_ascii_digit()) => {
            Some(Kind::Page(stem.to_string(), stem.to_string()))
        }
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// The retired player JSON (`playlist` of files by quality, `config` with title, poster and tracks).
async fn from_ppjson(http: &Http, id: &str, page: &str) -> Result<Extracted> {
    let pp = http.get_json(&format!("https://www.ndr.de/{id}-ppjson.json"), &[]).await.map_err(|e| {
        if e.code == "NOT_FOUND" {
            ExtractError::unavailable("NDR: this media is no longer online")
        } else {
            e
        }
    })?;
    let playlist = &pp["playlist"];
    let order = ["xs", "s", "m", "l", "xl"];
    let mut formats = Vec::new();
    for (fid, f) in playlist.as_object().into_iter().flatten() {
        let Some(src) = jstr(f, &["src"]).map(|s| abs_url(&s)) else { continue };
        let ext = url_ext(&src).unwrap_or_default();
        match ext.as_str() {
            "m3u8" => formats.push(Format::hls("hls", &src)),
            "f4m" => {}
            _ => {
                let quality = jstr(f, &["quality"]);
                let mut ff = Format::http(quality.as_deref().unwrap_or(fid), &src, if ext.is_empty() { "mp4" } else { &ext });
                ff.preference = quality.and_then(|q| order.iter().position(|o| *o == q)).map(|p| p as i32);
                if jstr(f, &["type"]).is_some_and(|t| t.starts_with("audio")) {
                    if ext.is_empty() {
                        ff.ext = "mp3".into();
                    }
                    ff = ff.audio_only("mp3");
                }
                formats.push(ff);
            }
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("NDR: no streams for this media"));
    }
    let config = &playlist["config"];
    let live = matches!(config["streamType"].as_str(), Some("httpVideoLive" | "httpAudioLive"));
    let mut subs: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for t in config["tracks"].as_array().into_iter().flatten() {
        if let Some(src) = jstr(t, &["src"]) {
            subs.entry(jstr(t, &["srclang"]).unwrap_or_else(|| "de".into())).or_default().push(Subtitle { url: url_join(page, &src), ext: "ttml".into(), name: None });
        }
    }
    let thumbnails: Vec<Thumbnail> = config["poster"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(_, p)| Some(Thumbnail { url: url_join(page, &jstr(p, &["src"])?), width: None, height: None }))
        .collect();
    let uploader = jstr(&pp, &["config", "branding"]).filter(|b| b != "-");
    let upload_date = jstr(&pp, &["config", "publicationDate"]).map(|d| d.chars().take(8).collect());
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title: jstr(config, &["title"]).unwrap_or_else(|| id.to_string()),
        extractor: "ndr:embed:base".into(),
        webpage_url: page.to_string(),
        uploader,
        upload_date,
        duration: jnum(config, &["duration"]),
        is_live: Some(live),
        thumbnail: thumbnails.last().map(|t| t.url.clone()),
        thumbnails,
        subtitles: subs,
        formats,
        ..Default::default()
    }))
}

async fn from_page(http: &Http, url: &str, id: &str, extractor: &str) -> Result<Extracted> {
    let (final_url, html) = http.get_text(url, &[]).await.map_err(|e| {
        if e.code == "NOT_FOUND" {
            ExtractError::unavailable("NDR: this page is no longer online")
        } else {
            e
        }
    })?;
    let title = meta(&html, &["og:title", "twitter:title"]);
    if let Some(r) = ard_players_result(&html, url, id, extractor, title) {
        if let Extracted::Video(m) = &r {
            geo_check(http, m).await?;
        }
        return Ok(r);
    }
    // Older pages: the embed URL or the NDR id of the player, read from the retired player JSON.
    let embed = meta(&html, &["embedurl"]).or_else(|| search(&html, &[r#"\bembedUrl["']\s*:\s*["']([^"']+)["']"#]));
    if let Some(e) = embed.as_deref().and_then(|e| path_parts(e).pop()) {
        if let Some(c) = Regex::new(r"^([\da-z]+)(?:-|~)").unwrap().captures(&e) {
            return from_ppjson(http, &c[1], &final_url).await;
        }
    }
    if let Some(pid) = search(&html, &[r#"\bvar\s*sophoraID\s*=\s*["']([a-z]+\d+)["']"#, r#"<iframe[^>]+id="pp_([\da-z]+)""#]) {
        return from_ppjson(http, &pid, &final_url).await;
    }
    Err(ExtractError::unavailable("NDR: no video or audio on this page"))
}

/// Germany-only files answer 403 outside Germany.
async fn geo_check(http: &Http, m: &Media) -> Result<()> {
    if let Some(f) = m.formats.iter().find(|f| f.url.contains("/de/") || f.url.contains("_de/")) {
        if let Err(e) = http.probe(&f.url, &[("Range", "bytes=0-0")]).await {
            if e.code == "HTTP_FORBIDDEN" {
                return Err(ExtractError::new("GEO_BLOCKED", "NDR: this programme plays only in Germany (try --proxy)"));
            }
        }
    }
    Ok(())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let njoy = host(url) == "n-joy.de";
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::PpJson(id) => from_ppjson(http, &id, url).await,
        Kind::Embed(id) => from_page(http, url, &id, if njoy { "njoy:embed" } else { "ndr:embed" }).await,
        Kind::Page(_, id) => from_page(http, url, &id, if njoy { "njoy" } else { "ndr" }).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(kind("http://www.ndr.de/fernsehen/Party-Poette-und-Parade,hafengeburtstag988.html"), Some(Kind::Page("Party-Poette-und-Parade".into(), "hafengeburtstag988".into())));
        assert_eq!(kind("https://www.ndr.de/geschichte/chronologie/der-stichtag-x,audio-3670704.html"), Some(Kind::Page("der-stichtag-x".into(), "audio-3670704".into())));
        assert_eq!(kind("http://www.ndr.de/fernsehen/sendungen/ndr_aktuell/ndraktuell28488-player.html"), Some(Kind::Embed("ndraktuell28488".into())));
        assert_eq!(kind("http://www.ndr.de/fernsehen/sendungen/visite/visite11010-externalPlayer.html"), Some(Kind::Embed("visite11010".into())));
        assert_eq!(kind("https://www.ndr.de/geschichte/ndr_retro/berichtevomtage1472~player.html"), Some(Kind::Embed("berichtevomtage1472".into())));
        assert_eq!(kind("http://www.ndr.de/soundcheck3366-ppjson.json"), Some(Kind::PpJson("soundcheck3366".into())));
        assert_eq!(kind("ndr:soundcheck3366"), Some(Kind::PpJson("soundcheck3366".into())));
        assert_eq!(
            kind("http://www.n-joy.de/events/reeperbahnfestival/doku948-player_image-bc168e87-5263-4d6d-bd27-bb643005a6de_theme-n-joy.html"),
            Some(Kind::Embed("doku948".into()))
        );
        assert_eq!(kind("http://www.n-joy.de/radio/webradio/morningshow209.html"), Some(Kind::Page("morningshow209".into(), "morningshow209".into())));
        assert_eq!(
            kind("http://www.n-joy.de/entertainment/comedy/comedy_contest/Benaissa-beim-NDR-Comedy-Contest,comedycontest2480.html"),
            Some(Kind::Page("Benaissa-beim-NDR-Comedy-Contest".into(), "comedycontest2480".into()))
        );
        assert!(kind("https://www.ndr.de/index.html").is_none());
        assert!(kind("https://www.mdr.de/video/x,video100.html").is_none());
    }
}
