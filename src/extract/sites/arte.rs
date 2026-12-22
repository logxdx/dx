//! Arte (`arte.tv/<lang>/videos/<id>/...`, the player's `api.arte.tv/api/player/v2/config/<lang>/<id>` and
//! `arte.tv/player/v5/index.php?json_url=...` embeds), through the player config API: one HLS master per language
//! version (dubbed, original with subtitles, audio description), ranked the way yt-dlp ranks them for the page's
//! language, with the subtitles the playlists carry. Programmes limited to some countries answer GEO_BLOCKED.

use crate::extract::util::{date_from_unix, host, jnum, jstr, path_parts, query_param, unix_from_iso};
use crate::extract::{hls, ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};
use serde_json::Value;

const LANGS: &[&str] = &["fr", "de", "en", "es", "it", "pl"];

pub fn matches(url: &str) -> bool {
    ids(url).is_some()
}

/// (edition language, programme id).
fn ids(url: &str) -> Option<(String, String)> {
    let h = host(url);
    let p = path_parts(url);
    let ok_id = |s: &str| {
        let b = s.as_bytes();
        s == "LIVE"
            || (s.len() == 12 && b[6] == b'-' && b[10] == b'-' && s[..6].chars().chain(s[7..10].chars()).all(|c| c.is_ascii_digit()) && matches!(b[11], b'A' | b'F'))
    };
    let (lang, id) = match h.as_str() {
        "arte.tv" if p.first().map(String::as_str) == Some("player") => return ids(&query_param(url, "json_url")?),
        "arte.tv" if p.get(1).map(String::as_str) == Some("videos") => (p.first()?.clone(), p.get(2)?.clone()),
        "api.arte.tv" if p.starts_with(&["api".into(), "player".into()]) && p.get(3).map(String::as_str) == Some("config") => (p.get(4)?.clone(), p.get(5)?.clone()),
        _ => return None,
    };
    (LANGS.contains(&lang.as_str()) && ok_id(&id)).then_some((lang, id))
}

/// Arte's code for the page language inside version codes (`VOF-STE[ANG]`).
fn lang_code(lang: &str) -> &'static str {
    match lang {
        "fr" => "F",
        "de" => "A",
        "en" => "E[ANG]",
        "es" => "E[ESP]",
        "it" => "E[ITA]",
        "pl" => "E[POL]",
        _ => "EU",
    }
}

/// The voice language of a version code as an ISO 639-1 code.
fn voice_lang(vlang: &str) -> Option<&'static str> {
    Some(match vlang {
        "F" => "fr",
        "A" => "de",
        "E[ANG]" => "en",
        "E[ESP]" => "es",
        "E[ITA]" => "it",
        "E[POL]" => "pl",
        _ => return None,
    })
}

/// yt-dlp's ranking of a version code for edition `lang` (higher is better, 0..63), and its voice language.
fn rank_version(code: &str, lang: &str) -> (i32, Option<&'static str>) {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| {
        regex::Regex::new(r"^V(O?)([FA]|E\[[A-Z]+\]|EU)?(AUD|)(?:(-ST)(M?)([FA]|E\[[A-Z]+\]|EU))?").unwrap()
    });
    let Some(c) = re.captures(code) else { return (-1, None) };
    let g = |i| c.get(i).map(|m| m.as_str()).unwrap_or("");
    let want = lang_code(lang);
    let bits = [g(2) == want, g(3).is_empty(), !g(1).is_empty(), g(6) == want, g(4).is_empty(), g(5).is_empty()];
    (bits.iter().fold(0, |acc, b| acc * 2 + *b as i32), voice_lang(g(2)))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (lang, id) = ids(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let config: Value = http
        .get_json(&format!("https://api.arte.tv/api/player/v2/config/{lang}/{id}"), &[("x-validated-age", "18")])
        .await?;
    let attrs = &config["data"]["attributes"];
    let geo = &attrs["restriction"]["geoblocking"];
    if geo["restrictedArea"].as_bool() == Some(true) {
        let code = jstr(geo, &["code"]).unwrap_or_default();
        let area = match code.as_str() {
            "DE_FR" => "Germany and France",
            "EUR_DE_FR" => "Germany, Austria, Switzerland and France",
            "SAT" => "Europe",
            _ => "some countries",
        };
        return Err(ExtractError::new("GEO_BLOCKED", format!("Arte: this programme plays only in {area} (try --proxy)")));
    }
    if attrs["rights"].is_null() {
        return Err(ExtractError::unavailable("Arte: not available in this language edition, or the broadcast rights expired"));
    }
    let mut formats = Vec::new();
    let mut secondary = Vec::new();
    let mut subtitles = std::collections::BTreeMap::new();
    for s in attrs["streams"].as_array().into_iter().flatten() {
        let Some(u) = jstr(s, &["url"]) else { continue };
        let v = &s["versions"][0];
        let code = jstr(v, &["eStat", "ml5"]).unwrap_or_else(|| "unknown".into());
        let short = jstr(v, &["shortLabel"]).unwrap_or_else(|| "?".into());
        let (rank, voice) = rank_version(&code, &lang);
        let proto = jstr(s, &["protocol"]).unwrap_or_default();
        let mut f = if proto.contains("HLS") {
            for (k, list) in hls::subtitles(http, &u, &[]).await {
                for sub in list {
                    // yt-dlp's tags: `-acc` for the hard-of-hearing track, `-forced` for one without the original voice.
                    let tag = if sub.url.contains("_MAL") { "-acc" } else if !sub.url.contains("_VO") { "-forced" } else { "" };
                    let key = format!("{}{tag}", k.trim_end_matches("-forced"));
                    let e: &mut Vec<_> = subtitles.entry(key).or_default();
                    if !e.iter().any(|x: &crate::extract::Subtitle| x.url == sub.url) {
                        e.push(sub);
                    }
                }
            }
            Format::hls(&code, &u)
        } else if proto == "HTTPS" {
            Format::http(&format!("https-{code}"), &u, "mp4")
        } else {
            continue;
        };
        f.format_note = Some(format!("{} [{short}]", jstr(v, &["label"]).unwrap_or_else(|| "unknown".into())));
        f.language = voice.map(str::to_string);
        f.preference = Some(rank - 63);
        if short.starts_with("cc") || short.starts_with("OGsub") {
            secondary.push(f);
        } else {
            formats.push(f);
        }
    }
    formats.extend(secondary);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Arte: no streams for this programme"));
    }
    let meta = &attrs["metadata"];
    let ts = jstr(attrs, &["rights", "begin"]).and_then(|s| unix_from_iso(&s));
    let thumbnails: Vec<Thumbnail> = meta["images"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| Some(Thumbnail { url: jstr(i, &["url"])?, width: None, height: None }))
        .collect();
    let title = jstr(meta, &["title"]);
    let sub = jstr(meta, &["subtitle"]);
    Ok(Extracted::Video(Media {
        id: jstr(meta, &["providerId"]).unwrap_or(id.clone()),
        title: match (&title, &sub) {
            (Some(t), Some(s)) => format!("{t} - {s}"),
            _ => title.clone().or(sub.clone()).unwrap_or(id.clone()),
        },
        extractor: "arte".into(),
        webpage_url: jstr(meta, &["link", "url"]).unwrap_or_else(|| format!("https://www.arte.tv/{lang}/videos/{id}/")),
        description: jstr(meta, &["description"]),
        duration: jnum(meta, &["duration", "seconds"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        is_live: attrs["live"].as_bool(),
        thumbnail: thumbnails.first().map(|t| t.url.clone()),
        thumbnails,
        uploader: Some("Arte".into()),
        formats,
        subtitles,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_versions() {
        assert_eq!(ids("https://www.arte.tv/en/videos/127395-112-A/the-world-in-images/"), Some(("en".into(), "127395-112-A".into())));
        assert_eq!(ids("https://api.arte.tv/api/player/v2/config/de/100605-013-A"), Some(("de".into(), "100605-013-A".into())));
        assert_eq!(
            ids("https://www.arte.tv/player/v5/index.php?json_url=https%3A%2F%2Fapi.arte.tv%2Fapi%2Fplayer%2Fv2%2Fconfig%2Fde%2F100605-013-A&lang=de"),
            Some(("de".into(), "100605-013-A".into()))
        );
        assert_eq!(ids("https://www.arte.tv/en/videos/RC-014035/x/"), None);
        // Dubbed into the edition's language first, then its audio-described dub, then the original with subtitles.
        let (dub, l) = rank_version("VA", "de");
        assert_eq!(l, Some("de"));
        assert!(dub > rank_version("VAAUD", "de").0);
        assert!(rank_version("VAAUD", "de").0 > rank_version("VOF-STA", "de").0);
    }
}
