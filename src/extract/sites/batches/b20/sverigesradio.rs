//! Sveriges Radio episodes (`sverigesradio.se/avsnitt/<id or slug>`) and article audio
//! (`/artikel/<slug>`, `/sida/artikel.aspx?...artikel=<id>`) through the web player's `playerajax` API, one link per
//! quality. The site's edge (Akamai) refuses some countries outright; for an episode by number dx then asks SR's open
//! API (`api.sr.se`) for the same podcast file, otherwise the answer is BLOCKED.

use super::common::{attrs, get_status, is_challenge, re};
use crate::extract::util::{html_unescape, jnum, jstr, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;
use std::sync::OnceLock;

const BASE: &str = "https://sverigesradio.se/sida/playerajax/";

#[derive(Debug, PartialEq)]
struct Target {
    /// "episode" or "publication".
    kind: &'static str,
    id: Option<String>,
    slug: Option<String>,
}

fn target(url: &str) -> Option<Target> {
    static EP: OnceLock<regex::Regex> = OnceLock::new();
    static PUB: OnceLock<regex::Regex> = OnceLock::new();
    if let Some(c) = re(&EP, r"^https?://(?:www\.)?sverigesradio\.se/(?:sida/)?avsnitt/(?:(\d+)|([\w-]+))(?:$|[#?])").captures(url) {
        return Some(Target { kind: "episode", id: c.get(1).map(|m| m.as_str().into()), slug: c.get(2).map(|m| m.as_str().into()) });
    }
    let c = re(&PUB, r"^https?://(?:www\.)?sverigesradio\.se/(?:sida/)?(?:artikel|gruppsida)(?:\.aspx\?.*?\bartikel=([0-9]+)|/([\w-]+))").captures(url)?;
    Some(Target { kind: "publication", id: c.get(1).map(|m| m.as_str().into()), slug: c.get(2).map(|m| m.as_str().into()) })
}

pub fn matches(url: &str) -> bool {
    target(url).is_some()
}

/// The audio id a page's player plays: its first `audio-button`, else the page id of its GTM metadata.
fn page_audio_id(html: &str) -> Option<String> {
    static BTN: OnceLock<regex::Regex> = OnceLock::new();
    static GTM: OnceLock<regex::Regex> = OnceLock::new();
    if let Some(m) = re(&BTN, r#"<[a-z]+[^>]+class="[^"]*\baudio-button\b[^"]*"[^>]*>"#).find(html) {
        let a = attrs(m.as_str());
        if let Some(id) = a.get("data-audio-id").or(a.get("data-publication-id")).filter(|s| !s.is_empty()) {
            return Some(id.clone());
        }
    }
    let c = re(&GTM, r#"(?s)<[a-z]+[^>]+id="gtm-metadata"[^>]*>(.*?)</"#).captures(html)?;
    let v: Value = serde_json::from_str(&html_unescape(&c[1])).ok()?;
    jstr(&v, &["pageId"])
}

/// GET JSON from sverigesradio.se; `None` when its edge refuses us (Akamai "Access Denied").
async fn sr_json(http: &Http, url: &str) -> Result<Option<Value>> {
    match get_status(http, url, &[("Accept", "application/json")]).await {
        Ok((200, _, body)) => Ok(serde_json::from_str(&body).ok()),
        Ok((404, ..)) => Err(ExtractError::unavailable("Sveriges Radio: not found")),
        Ok((_, _, body)) if is_challenge(&body) => Ok(None),
        Ok((s, ..)) => Err(ExtractError::new("HTTP_STATUS", format!("Sveriges Radio answered {s}"))),
        Err(e) if e.code == "BLOCKED" => Ok(None),
        Err(e) => Err(e),
    }
}

fn audio_format(u: &str, coding: Option<u64>) -> Format {
    static ABR: OnceLock<regex::Regex> = OnceLock::new();
    let ext = url_ext(u).unwrap_or_else(|| "mp3".into());
    let abr = re(&ABR, r"_a(\d+)\.m4a").captures(u).and_then(|c| c[1].parse::<f64>().ok()).or(match coding {
        Some(5) => Some(128.0),
        Some(11) => Some(192.0),
        Some(12) => Some(32.0),
        Some(13) => Some(96.0),
        _ => None,
    });
    let id = coding.map(|c| c.to_string()).unwrap_or_else(|| ext.clone());
    let mut f = Format::http(&id, u, &ext).audio_only(if ext == "m4a" { "aac" } else { "mp3" });
    f.abr = abr;
    f
}

/// The open API's episode, for when the web player's API is refused.
async fn open_api_episode(http: &Http, id: &str, url: &str) -> Result<Media> {
    let d = http.get_json(&format!("https://api.sr.se/api/v2/episodes/get?id={id}&format=json"), &[]).await.map_err(|e| {
        if e.code == "NOT_FOUND" {
            ExtractError::unavailable("Sveriges Radio: episode not found")
        } else {
            e
        }
    })?;
    let ep = &d["episode"];
    let mut formats: Vec<Format> = Vec::new();
    for k in ["downloadpodfile", "listenpodfile"] {
        if let Some(u) = jstr(ep, &[k, "url"]).filter(|u| u.starts_with("http")) {
            if !formats.iter().any(|f| f.url == u) {
                let mut f = audio_format(&u, None);
                f.format_id = k.trim_end_matches("podfile").to_string();
                f.filesize = jnum(ep, &[k, "filesizeinbytes"]).map(|n| n as u64);
                formats.push(f);
            }
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::new("BLOCKED", "Sveriges Radio refused this country and its open API has no podcast file for this episode; try --proxy"));
    }
    Ok(Media {
        id: id.to_string(),
        title: jstr(ep, &["title"]).unwrap_or_else(|| id.to_string()),
        extractor: "sverigesradio:episode".into(),
        webpage_url: url.to_string(),
        description: jstr(ep, &["description"]),
        uploader: jstr(ep, &["program", "name"]),
        duration: jnum(ep, &["listenpodfile", "duration"]).or_else(|| jnum(ep, &["downloadpodfile", "duration"])),
        thumbnail: jstr(ep, &["imageurltemplate"]).or_else(|| jstr(ep, &["imageurl"])),
        formats,
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let t = target(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let blocked = || ExtractError::blocked("sverigesradio.se");
    let id = match &t.id {
        Some(id) => id.clone(),
        None => {
            let (status, _, html) = get_status(http, url, &[]).await?;
            if is_challenge(&html) || status == 403 {
                return Err(blocked());
            }
            if status == 404 {
                return Err(ExtractError::unavailable("Sveriges Radio: page not found"));
            }
            page_audio_id(&html).ok_or_else(|| ExtractError::unavailable("Sveriges Radio: no audio on this page"))?
        }
    };
    let Some(meta) = sr_json(http, &format!("{BASE}audiometadata?id={id}&type={}", t.kind)).await? else {
        if t.kind == "episode" {
            return Ok(Extracted::Video(open_api_episode(http, &id, url).await?));
        }
        return Err(blocked());
    };
    let item = &meta["items"][0];
    let mut formats: Vec<Format> = Vec::new();
    for q in ["low", "medium", "high"] {
        let Ok(Some(d)) = sr_json(http, &format!("{BASE}getaudiourl?id={id}&type={}&format=iis&quality={q}", t.kind)).await else { continue };
        let Some(u) = jstr(&d, &["audioUrl"]).filter(|u| u.starts_with("http")) else { continue };
        if formats.iter().any(|f| f.url == u) {
            continue;
        }
        formats.push(audio_format(&u, d["codingFormat"].as_u64()));
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Sveriges Radio: no audio link for this item"));
    }
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(item, &["subtitle"]).unwrap_or(id),
        extractor: format!("sverigesradio:{}", t.kind),
        webpage_url: url.to_string(),
        description: jstr(item, &["description"]),
        uploader: jstr(item, &["title"]),
        duration: jnum(item, &["duration"]),
        thumbnail: jstr(item, &["displayimageurl"]),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_pages() {
        assert_eq!(target("https://sverigesradio.se/avsnitt/1140922?programid=1300").map(|t| (t.kind, t.id)), Some(("episode", Some("1140922".into()))));
        assert_eq!(
            target("https://sverigesradio.se/avsnitt/p4-live-med-first-aid-kit-scandinavium-mars-2023").map(|t| t.slug),
            Some(Some("p4-live-med-first-aid-kit-scandinavium-mars-2023".into()))
        );
        assert_eq!(target("https://sverigesradio.se/sida/artikel.aspx?programid=83&artikel=7038546").map(|t| (t.kind, t.id)), Some(("publication", Some("7038546".into()))));
        assert_eq!(target("https://sverigesradio.se/sida/gruppsida.aspx?programid=3304&grupp=6247&artikel=7146887").and_then(|t| t.id), Some("7146887".into()));
        assert_eq!(
            target("https://sverigesradio.se/artikel/tysk-fotbollsfeber-bayern-munchens-10-ariga-segersvit-kan-brytas").map(|t| t.kind),
            Some("publication")
        );
        assert!(!matches("https://sverigesradio.se/avsnitt/1140922/extra"));
        assert!(!matches("https://sverigesradio.se/"));
        assert_eq!(page_audio_id(r#"<button class="audio-button x" data-audio-id="8360345">"#).as_deref(), Some("8360345"));
        assert_eq!(page_audio_id(r#"<script id="gtm-metadata" type="application/json">{"pageId":"2160416"}</script>"#).as_deref(), Some("2160416"));
        let f = audio_format("https://x/a_a192.m4a", Some(11));
        assert_eq!(f.abr, Some(192.0));
        assert_eq!(f.acodec.as_deref(), Some("aac"));
        assert_eq!(audio_format("https://x/a.mp3", Some(5)).abr, Some(128.0));
    }
}
