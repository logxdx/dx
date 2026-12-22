//! Yle Areena (`areena.yle.fi/1-<id>`, podcasts `areena.yle.fi/podcastit/1-<id>`), through the player's preview API:
//! the HLS manifest of the programme (or live event), the podcast's audio file, and the SRT subtitles. Programmes Yle
//! may only show in Finland answer GEO_BLOCKED from elsewhere; old programmes still hosted on Kaltura go to that
//! extractor.

use crate::extract::util::{date_from_unix, host, jnum, jstr, json_ld, path_parts, unix_from_iso, url_ext};
use crate::extract::{hls, ExtractError, Extracted, Format, Http, Media, Result, Subtitle, Thumbnail};
use serde_json::Value;

/// (id, is a podcast).
fn ids(url: &str) -> Option<(String, bool)> {
    if host(url) != "areena.yle.fi" {
        return None;
    }
    let p = path_parts(url);
    let (podcast, id) = match p.first().map(String::as_str) {
        Some("podcastit") => (true, p.get(1)?),
        _ => (false, p.first()?),
    };
    (id.len() > 2 && id.chars().all(|c| c.is_ascii_digit() || c == '-') && id.contains('-')).then(|| (id.clone(), podcast))
}

pub fn matches(url: &str) -> bool {
    ids(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (id, podcast) = ids(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let page = http.get_text(url, &[]).await.map(|(_, h)| h).unwrap_or_default();
    let ld = json_ld(&page).into_iter().find(|v| v.get("name").is_some() || v.get("title").is_some()).unwrap_or(Value::Null);
    let data = http
        .get_json(
            &format!("https://player.api.yle.fi/v1/preview/{id}.json?app_id=player_static_prod&app_key=8930d72170e48303cf5f3867780d549b"),
            &[("Origin", "https://areena.yle.fi"), ("Referer", "https://areena.yle.fi/")],
        )
        .await?;
    let data = &data["data"];
    let ondemand = &data["ongoing_ondemand"];
    let event = &data["ongoing_event"];
    let (meta, live) = if podcast && jstr(ondemand, &["media_url"]).is_some() {
        (ondemand, false)
    } else if jstr(event, &["manifest_url"]).is_some() {
        (event, true)
    } else if jstr(ondemand, &["manifest_url"]).is_some() {
        (ondemand, false)
    } else if let Some(k) = jstr(ondemand, &["kaltura", "id"]) {
        return Ok(Extracted::Url { url: super::kaltura::canonical("1955031", &k) });
    } else if data["gone"].is_object() {
        return Err(ExtractError::unavailable("Yle Areena: this programme is no longer available"));
    } else if let Some(r) = jstr(data, &["not_allowed", "reason"]).or_else(|| data["not_allowed"].is_object().then(|| "region".into())) {
        if r.to_ascii_lowercase().contains("region") || r.to_ascii_lowercase().contains("geo") {
            return Err(ExtractError::new("GEO_BLOCKED", "Yle Areena: this programme plays only in Finland (try --proxy)"));
        }
        return Err(ExtractError::unavailable(format!("Yle Areena: not available ({r})")));
    } else {
        return Err(ExtractError::unavailable("Yle Areena: no media for this programme"));
    };
    let mut formats = Vec::new();
    let mut subtitles: std::collections::BTreeMap<String, Vec<Subtitle>> = std::collections::BTreeMap::new();
    if let (true, Some(u)) = (podcast, jstr(meta, &["media_url"])) {
        let ext = url_ext(&u).unwrap_or_else(|| "mp3".into());
        formats.push(Format::http(&ext, &u, &ext).audio_only(&ext));
    } else if let Some(u) = jstr(meta, &["manifest_url"]) {
        // Finland-only programmes list a manifest the CDN refuses elsewhere.
        if jstr(meta, &["region"]).as_deref() == Some("Finland") {
            if let Err(e) = http.get_text(&u, &[]).await {
                if matches!(e.code, "HTTP_FORBIDDEN" | "GEO_BLOCKED") {
                    return Err(ExtractError::new("GEO_BLOCKED", "Yle Areena: this programme plays only in Finland (try --proxy)"));
                }
            }
        }
        subtitles = hls::subtitles(http, &u, &[]).await;
        formats.push(Format::hls("hls", &u));
    }
    for s in meta["subtitles"].as_array().into_iter().flatten() {
        let Some(u) = jstr(s, &["uri"]) else { continue };
        let lang = jstr(s, &["language"]).unwrap_or_else(|| "und".into());
        subtitles.entry(lang).or_default().push(Subtitle { url: u, ext: "srt".into(), name: jstr(s, &["kind"]) });
    }
    let ts = jstr(meta, &["start_time"]).and_then(|s| unix_from_iso(&s));
    let thumbs: Vec<Thumbnail> = match &ld["thumbnailUrl"] {
        Value::String(s) => vec![Thumbnail { url: s.clone(), width: None, height: None }],
        Value::Array(a) => a.iter().filter_map(|v| v.as_str()).map(|s| Thumbnail { url: s.into(), width: None, height: None }).collect(),
        _ => Vec::new(),
    };
    let title = jstr(meta, &["title", "fin"]).or_else(|| jstr(meta, &["title", "swe"])).or_else(|| jstr(&ld, &["name"])).unwrap_or(id.clone());
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title,
        extractor: "yle_areena".into(),
        webpage_url: url.to_string(),
        description: jstr(meta, &["description", "fin"]).or_else(|| jstr(meta, &["description", "swe"])),
        channel: jstr(meta, &["series", "title", "fin"]),
        duration: if live { None } else { jnum(meta, &["duration", "duration_in_seconds"]) },
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        is_live: Some(live),
        age_limit: meta["content_rating"]["age_restriction"].as_u64().map(|a| a as u32),
        thumbnail: thumbs.first().map(|t| t.url.clone()),
        thumbnails: thumbs,
        formats,
        subtitles,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_() {
        assert_eq!(ids("https://areena.yle.fi/1-4371942"), Some(("1-4371942".into(), false)));
        assert_eq!(ids("https://areena.yle.fi/podcastit/1-71022852"), Some(("1-71022852".into(), true)));
        assert_eq!(ids("https://areena.yle.fi/tv"), None);
    }
}
