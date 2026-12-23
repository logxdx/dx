//! PRX (`beta.prx.org` / `listen.prx.org` / `prx.org`: `stories/<id>`, `series/<id>`, `accounts/<id>`; and the PRX
//! Exchange pages they now redirect to, `exchange.prx.org/pieces/<id>` and `exchange.prx.org/series/<id>`).
//!
//! yt-dlp reads PRX's CMS API (`cms.prx.org/api/v1`), which dx tries first; it now refuses anonymous callers, so a
//! story then follows its beta.prx.org link to where it lives now: a podcast episode on PRX's player (handed to dx's
//! feed reader as that feed's episode), or its Exchange page (the player's audio versions: a version with one file is
//! the story, a version split into parts is a playlist of its parts, `#dx-item=<n>`). A series is read from its
//! Exchange page (its latest pieces). Accounts exist only in the CMS API and answer LOGIN_REQUIRED when it refuses.
//! PRX's firewall answers browser User-Agents from non-browser clients with an empty 202, so dx names itself there.

use super::common::{attributes, clean_html, get_json_lenient, get_text_status, item_link, re, split_item};
use crate::extract::util::{date_from_unix, html_unescape, jnum, jpath, jstr, query_param, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;
use std::sync::OnceLock;

const API: &str = "https://cms.prx.org/api/v1/";
const UA: &str = concat!("dx/", env!("CARGO_PKG_VERSION"));

#[derive(Debug, PartialEq, Clone, Copy)]
enum Kind {
    Story,
    Series,
    Account,
}

fn parts(url: &str) -> Option<(Kind, String)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    static EX: OnceLock<regex::Regex> = OnceLock::new();
    let url = split_item(url).0;
    if let Some(c) = re(&RE, r"^https?://(?:(?:beta|listen)\.)?prx\.org/(stories|series|accounts)/(\d+)").captures(&url) {
        let k = match &c[1] {
            "stories" => Kind::Story,
            "series" => Kind::Series,
            _ => Kind::Account,
        };
        return Some((k, c[2].to_string()));
    }
    let c = re(&EX, r"^https?://exchange\.prx\.org/(pieces|series)/(\d+)").captures(&url)?;
    Some((if &c[1] == "pieces" { Kind::Story } else { Kind::Series }, c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    parts(url).is_some()
}

fn embedded<'a>(v: &'a Value, section: &str) -> &'a Value {
    jpath(v, &["_embedded", &format!("prx:{section}")]).unwrap_or(&Value::Null)
}

fn enclosure(v: &Value) -> Option<String> {
    jstr(v, &["_links", "enclosure", "href"]).filter(|u| u.starts_with("http"))
}

/// A story from the CMS API: one media, or its audio pieces as a playlist.
fn api_story(v: &Value, id: &str, url: &str) -> Result<Extracted> {
    let title = jstr(v, &["title"]).unwrap_or_else(|| id.to_string());
    let mut pieces: Vec<&Value> = embedded(embedded(v, "audio"), "items").as_array().map(|a| a.iter().collect()).unwrap_or_default();
    pieces.sort_by_key(|p| jnum(p, &["position"]).map(|n| n as i64).unwrap_or(0));
    let formats: Vec<Format> = pieces
        .iter()
        .filter_map(|p| {
            let u = enclosure(p)?;
            let ext = jstr(p, &["contentType"]).and_then(|m| crate::extract::util::mime_ext(&m).map(str::to_string)).unwrap_or_else(|| "mp3".into());
            let codec = super::common::audio_codec(&ext);
            let mut f = Format::http(&jstr(p, &["id"]).unwrap_or_else(|| ext.clone()), &u, &ext).audio_only(codec);
            f.format_note = jstr(p, &["label"]);
            f.filesize = jnum(p, &["size"]).map(|n| n as u64);
            f.asr = jnum(p, &["frequency"]).map(|n| (n * 1000.0) as u32);
            f.abr = jnum(p, &["bitRate"]);
            Some(f)
        })
        .collect();
    let ts = jstr(v, &["releasedAt"]).or_else(|| jstr(v, &["publishedAt"])).and_then(|t| unix_from_iso(&t));
    let base = Media {
        id: id.to_string(),
        title: title.clone(),
        extractor: "PRXStory".into(),
        webpage_url: url.to_string(),
        description: jstr(v, &["description"]).map(|d| clean_html(&d)).filter(|d| !d.is_empty()).or_else(|| jstr(v, &["shortDescription"])),
        duration: jnum(v, &["duration"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        channel: jstr(embedded(v, "series"), &["title"]),
        uploader: jstr(embedded(v, "account"), &["name"]),
        thumbnail: enclosure(embedded(v, "image")),
        tags: v["tags"].as_array().into_iter().flatten().filter_map(|t| t.as_str().map(str::to_string)).collect(),
        ..Default::default()
    };
    one_or_parts(base, formats, url)
}

/// The story itself when it has one file; with several, the part `#dx-item=<n>` asks for, or a playlist of parts.
fn one_or_parts(base: Media, formats: Vec<Format>, url: &str) -> Result<Extracted> {
    let (page, item) = split_item(url);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("PRX: this story has no audio"));
    }
    if formats.len() == 1 {
        return Ok(Extracted::Video(Media { formats, ..base }));
    }
    if let Some(n) = item.and_then(|i| i.parse::<usize>().ok()).filter(|n| (1..=formats.len()).contains(n)) {
        let f = formats[n - 1].clone();
        return Ok(Extracted::Video(Media {
            id: format!("{}_part{n}", base.id),
            title: f.format_note.clone().unwrap_or_else(|| base.title.clone()),
            webpage_url: url.to_string(),
            duration: None,
            formats: vec![f],
            ..base
        }));
    }
    let entries = formats
        .iter()
        .enumerate()
        .map(|(i, f)| Entry {
            url: item_link(&page, &(i + 1).to_string()),
            id: Some(format!("{}_part{}", base.id, i + 1)),
            title: Some(f.format_note.clone().unwrap_or_else(|| format!("{} (part {})", base.title, i + 1))),
            ..Default::default()
        })
        .collect();
    Ok(Extracted::Playlist(Playlist { id: base.id, title: base.title, extractor: "PRXStory".into(), webpage_url: page, uploader: base.uploader, entries }))
}

/// The player files of an Exchange piece page, by audio version: (version id, [(url, title, duration)]).
fn exchange_versions(html: &str) -> Vec<(String, Vec<(String, Option<String>, Option<f64>)>)> {
    static PLAYER: OnceLock<regex::Regex> = OnceLock::new();
    static LI: OnceLock<regex::Regex> = OnceLock::new();
    let mut out: Vec<(String, Vec<_>)> = Vec::new();
    let marks: Vec<(usize, String)> = re(&PLAYER, r#"id="player_(\d+)""#).captures_iter(html).map(|c| (c.get(0).unwrap().start(), c[1].to_string())).collect();
    for li in re(&LI, r#"<li\b[^>]*\bdata-audio_file_id="[^>]*>"#).find_iter(html) {
        let a = attributes(li.as_str());
        let get = |k: &str| a.get(k).cloned().unwrap_or_default();
        if get("data-type").is_empty() || get("data-token").is_empty() {
            continue;
        }
        let u = format!(
            "{}{}",
            if get("data-domain").is_empty() { "https://exchange.prx.org/".into() } else { get("data-domain") },
            ["pub", &get("data-type"), &get("data-audio_file_id"), &get("data-use"), &get("data-expires"), &get("data-token"), &get("data-derivative")].join("/")
        );
        let version = marks.iter().rev().find(|(p, _)| *p < li.start()).map(|(_, v)| v.clone()).unwrap_or_default();
        let entry = (u, a.get("title").map(|t| t.trim().to_string()).filter(|t| !t.is_empty()), get("data-duration").parse::<f64>().ok());
        match out.iter_mut().find(|(v, _)| *v == version) {
            Some((_, files)) => files.push(entry),
            None => out.push((version, vec![entry])),
        }
    }
    out
}

fn exchange_story(html: &str, id: &str, url: &str) -> Result<Extracted> {
    static H1: OnceLock<regex::Regex> = OnceLock::new();
    let title = re(&H1, r"(?s)<h1[^>]*>(.*?)</h1>").captures(html).map(|c| clean_html(&c[1])).filter(|t| !t.is_empty()).unwrap_or_else(|| id.to_string());
    let versions = exchange_versions(html);
    // The version in one file (the whole story) if there is one, else the first.
    let Some((_, files)) = versions.iter().find(|(_, f)| f.len() == 1).or(versions.first()) else {
        if html.contains("login_required") || html.contains("Log in to listen") {
            return Err(ExtractError::login("PRX: this piece's audio is only for signed-in Exchange members"));
        }
        return Err(ExtractError::unavailable("PRX: this piece has no audio"));
    };
    let duration = if files.len() == 1 { files[0].2 } else { None };
    let formats = files
        .iter()
        .map(|(u, t, _)| {
            // The `/pub/` link redirects to the file; Exchange's firewall wants the same honest User-Agent.
            let mut f = Format::http("mp3", u, "mp3").audio_only("mp3").header("User-Agent", UA);
            f.format_note = t.clone();
            f
        })
        .collect();
    let base = Media {
        id: id.to_string(),
        title: html_unescape(&title),
        extractor: "PRXStory".into(),
        webpage_url: url.to_string(),
        description: crate::extract::util::meta(html, &["og:description", "description"]).map(|d| html_unescape(&d)),
        thumbnail: crate::extract::util::meta(html, &["og:image"]),
        duration,
        ..Default::default()
    };
    one_or_parts(base, formats, url)
}

fn exchange_series(html: &str, id: &str, url: &str) -> Playlist {
    static H1: OnceLock<regex::Regex> = OnceLock::new();
    static PIECE: OnceLock<regex::Regex> = OnceLock::new();
    let title = re(&H1, r"(?s)<h1[^>]*>(.*?)</h1>").captures(html).map(|c| clean_html(&c[1])).filter(|t| !t.is_empty()).unwrap_or_else(|| id.to_string());
    let mut seen = std::collections::HashSet::new();
    let entries = re(&PIECE, r#"href="(?:https://exchange\.prx\.org)?/pieces/(\d+)[^"]*""#)
        .captures_iter(html)
        .filter(|c| seen.insert(c[1].to_string()))
        .map(|c| Entry { url: format!("https://exchange.prx.org/pieces/{}", &c[1]), id: Some(c[1].to_string()), ..Default::default() })
        .collect();
    Playlist { id: id.to_string(), title: html_unescape(&title), extractor: "PRXSeries".into(), webpage_url: url.to_string(), uploader: None, entries }
}

/// Every item of a paginated CMS API list (`series/<id>/stories`, `accounts/<id>/series`, ...) as entries.
async fn api_entries(http: &Http, path: &str, kind: &str) -> Result<Vec<Entry>> {
    let mut out = Vec::new();
    let mut total = 0u64;
    for page in 1..=200 {
        let v = http.get_json(&format!("{API}{path}?page={page}&per=100"), &[]).await?;
        let items = embedded(&v, "items").as_array().cloned().unwrap_or_default();
        if items.is_empty() {
            break;
        }
        for it in &items {
            let Some(id) = jstr(it, &["id"]) else { continue };
            out.push(Entry {
                url: format!("https://beta.prx.org/{kind}/{id}"),
                title: jstr(it, &["title"]),
                duration: jnum(it, &["duration"]),
                id: Some(id),
                ..Default::default()
            });
        }
        total += jnum(&v, &["count"]).map(|n| n as u64).unwrap_or(items.len() as u64);
        if total >= jnum(&v, &["total"]).map(|n| n as u64).unwrap_or(0) {
            break;
        }
    }
    Ok(out)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (kind, id) = parts(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let path = match kind {
        Kind::Story => format!("stories/{id}"),
        Kind::Series => format!("series/{id}"),
        Kind::Account => format!("accounts/{id}"),
    };
    let (status, v) = get_json_lenient(http, &format!("{API}{path}"), &[("User-Agent", UA)]).await?;
    if status == 200 && v.get("id").is_some() {
        return match kind {
            Kind::Story => api_story(&v, &id, url),
            Kind::Series => Ok(Extracted::Playlist(Playlist {
                title: jstr(&v, &["title"]).unwrap_or_else(|| id.clone()),
                entries: api_entries(http, &format!("series/{id}/stories"), "stories").await?,
                id,
                extractor: "PRXSeries".into(),
                webpage_url: url.to_string(),
                uploader: jstr(embedded(&v, "account"), &["name"]),
            })),
            Kind::Account => {
                let mut entries = api_entries(http, &format!("accounts/{id}/series"), "series").await?;
                entries.extend(api_entries(http, &format!("accounts/{id}/stories"), "stories").await?);
                Ok(Extracted::Playlist(Playlist {
                    title: jstr(&v, &["name"]).unwrap_or_else(|| id.clone()),
                    id,
                    extractor: "PRXAccount".into(),
                    webpage_url: url.to_string(),
                    uploader: jstr(&v, &["name"]),
                    entries,
                }))
            }
        };
    }
    if status == 404 {
        return Err(ExtractError::unavailable("PRX: no such story, series or account"));
    }
    // The CMS API refused (it wants a signed-in client, or its firewall answered an empty 202): the public Exchange
    // pages.
    let ex = match kind {
        Kind::Story => format!("https://exchange.prx.org/pieces/{id}?m=false"),
        Kind::Series => format!("https://exchange.prx.org/series/{id}?m=false"),
        Kind::Account if status == 202 => return Err(ExtractError::blocked("cms.prx.org")),
        Kind::Account => return Err(ExtractError::login("PRX: account listings come only from PRX's CMS API, which now requires a signed-in client")),
    };
    // Exchange's firewall answers browser User-Agents from non-browser clients with an empty 202; dx names itself.
    // A story's beta.prx.org link redirects to where it lives now: its Exchange piece, or a podcast episode on PRX's
    // player (`play.prx.org/listen?ge=<guid>&uf=<feed>`), which dx's feed reader resolves.
    let start = if kind == Kind::Story { format!("https://beta.prx.org/stories/{id}") } else { ex };
    let (status, final_url, html) = get_text_status(http, &start, &[("User-Agent", UA)]).await?;
    if let (Some(guid), Some(feed_url)) = (query_param(&final_url, "ge"), query_param(&final_url, "uf")) {
        if crate::extract::util::host(&final_url) == "play.prx.org" && feed_url.starts_with("http") {
            return Ok(Extracted::Url { url: crate::extract::sites::feed::episode_url(&feed_url, &guid) });
        }
    }
    if status == 202 && html.trim().is_empty() {
        return Err(ExtractError::blocked("exchange.prx.org"));
    }
    if status == 404 {
        return Err(ExtractError::unavailable("PRX: no such story or series (or it isn't public on PRX Exchange)"));
    }
    if status >= 400 {
        return Err(ExtractError::new("HTTP_STATUS", format!("PRX Exchange answered {status}")));
    }
    match kind {
        Kind::Story => exchange_story(&html, &id, url),
        _ => Ok(Extracted::Playlist(exchange_series(&html, &id, url))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(parts("https://beta.prx.org/stories/399200"), Some((Kind::Story, "399200".into())));
        assert_eq!(parts("https://listen.prx.org/stories/399200"), Some((Kind::Story, "399200".into())));
        assert_eq!(parts("https://beta.prx.org/series/36252"), Some((Kind::Series, "36252".into())));
        assert_eq!(parts("https://beta.prx.org/accounts/206"), Some((Kind::Account, "206".into())));
        assert_eq!(parts("https://exchange.prx.org/pieces/400404?m=false"), Some((Kind::Story, "400404".into())));
        assert_eq!(parts("https://exchange.prx.org/series/36252-outside-in"), Some((Kind::Series, "36252".into())));
        assert_eq!(parts("https://beta.prx.org/stories/399200#dx-item=2"), Some((Kind::Story, "399200".into())));
        assert!(parts("https://beta.prx.org/search").is_none());
    }

    #[test]
    fn exchange() {
        let h = r#"<h1>Cafe Chill (Episode 2022-01)</h1>
<div class="html-prx-player" id="player_1"><ul>
<li data-audio_file_id="11" data-derivative="broadcast.mp3" data-domain="https://exchange.prx.org/" data-duration="60" data-expires="99" data-piece_id="4" data-token="aa" data-type="audio_file" data-use="prxplayer" title="01 Billboard">
<li data-audio_file_id="12" data-derivative="broadcast.mp3" data-domain="https://exchange.prx.org/" data-duration="300" data-expires="99" data-piece_id="4" data-token="bb" data-type="audio_file" data-use="prxplayer" title="02 Segment">
</ul></div><div class="html-prx-player" id="player_2"><ul>
<li data-audio_file_id="10" data-derivative="broadcast.mp3" data-domain="https://exchange.prx.org/" data-duration="3540" data-expires="99" data-piece_id="4" data-token="cc" data-type="audio_file" data-use="prxplayer" title="Combined Hour">
</ul></div>"#;
        let v = exchange_versions(h);
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].1[1].0, "https://exchange.prx.org/pub/audio_file/12/prxplayer/99/bb/broadcast.mp3");
        let Extracted::Video(m) = exchange_story(h, "4", "https://beta.prx.org/stories/4").unwrap() else { panic!() };
        assert_eq!(m.title, "Cafe Chill (Episode 2022-01)");
        assert_eq!(m.duration, Some(3540.0));
        assert!(m.formats[0].url.contains("/10/"));
        // Only the split version: a playlist of parts, each part by its fragment.
        let split = h.split("<div class=\"html-prx-player\" id=\"player_2\">").next().unwrap();
        let Extracted::Playlist(p) = exchange_story(split, "4", "https://beta.prx.org/stories/4").unwrap() else { panic!() };
        assert_eq!(p.entries.len(), 2);
        assert_eq!(p.entries[1].url, "https://beta.prx.org/stories/4#dx-item=2");
        let Extracted::Video(m) = exchange_story(split, "4", &p.entries[1].url).unwrap() else { panic!() };
        assert_eq!((m.id.as_str(), m.title.as_str()), ("4_part2", "02 Segment"));
    }
}
