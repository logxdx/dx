//! 3Cat (TV3, Catalunya Ràdio; `3cat.cat/3cat/<slug>/video|audio/<id>`, `3cat.cat/tv3/sx3/...`): the
//! `api-media.3cat.cat/pvideo/media.jsp` answer gives the MP4s by quality (or an MP3), a DASH manifest, subtitles and
//! the metadata. Programmes limited to Spain answer GEO_BLOCKED when the API says so.

use crate::extract::util::{date_from_unix, parse_duration, unix_from_iso, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle, Thumbnail};
use std::collections::BTreeMap;

pub fn matches(url: &str) -> bool {
    parse(url).is_some()
}

/// (`video` or `audio`, id).
fn parse(url: &str) -> Option<(String, String)> {
    let re = crate::extract::util::regex_cached(r"^https?://(?:www\.)?3cat\.cat/(?:3cat|tv3/sx3)/[^/?#]+/(video|audio)/(\d+)").ok()?;
    let c = re.captures(url)?;
    Some((c[1].to_string(), c[2].to_string()))
}

/// Width and height from a label such as `720p` or `640x360`.
fn resolution(label: &str) -> (Option<u32>, Option<u32>) {
    if let Some(c) = crate::extract::util::regex_cached(r"\b(\d+)[xX×](\d+)\b").unwrap().captures(label) {
        return (c[1].parse().ok(), c[2].parse().ok());
    }
    if let Some(c) = crate::extract::util::regex_cached(r"(?i)\b(\d+)[pi]\b").unwrap().captures(label) {
        return (None, c[1].parse().ok());
    }
    (None, None)
}

/// yt-dlp's reading of `codi_etic.id`: `CE_TP` is for all ages, `CE_<n>` from age n.
fn age_limit(code: &str) -> Option<u32> {
    match code.split('_').collect::<Vec<_>>().as_slice() {
        [_, "TP"] => Some(0),
        [_, n] => n.parse().ok(),
        _ => None,
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (kind, id) = parse(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let api = format!("https://api-media.3cat.cat/pvideo/media.jsp?media={kind}&idint={id}&format=dm");
    let media = http.get_json(&api, &[]).await?;
    let info = &media["informacio"];
    let title = info["titol"].as_str().ok_or_else(|| {
        let why = media["error"]["descripcio"].as_str().or(info["estat"]["descripcio"].as_str()).unwrap_or("not found");
        ExtractError::unavailable(format!("3Cat: {why}"))
    })?;
    let mut formats = Vec::new();
    match &media["media"]["url"] {
        serde_json::Value::Array(list) => {
            for f in list {
                let Some(u) = f["file"].as_str().filter(|u| u.starts_with("http")) else { continue };
                if url_ext(u).as_deref() == Some("mpd") {
                    formats.push(Format::dash("dash", u));
                    continue;
                }
                let label = f["label"].as_str().unwrap_or("http");
                let (width, height) = resolution(label);
                formats.push(Format { width, height, ..Format::http(label, u, url_ext(u).as_deref().unwrap_or("mp4")) });
            }
        }
        serde_json::Value::String(u) => {
            let ext = url_ext(u).unwrap_or_else(|| if kind == "audio" { "mp3".into() } else { "mp4".into() });
            let f = Format::http(&ext, u, &ext);
            formats.push(if kind == "audio" { f.audio_only(if ext == "mp3" { "mp3" } else { "aac" }) } else { f });
        }
        _ => {}
    }
    if formats.is_empty() {
        if media["media"]["geo"].as_str().is_some_and(|g| g != "TOTS") || media["error"].to_string().contains("geo") {
            return Err(ExtractError::new("GEO_BLOCKED", "3Cat: this programme plays only in Spain"));
        }
        return Err(ExtractError::unavailable("3Cat returned no streams"));
    }
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    let subs = match &media["subtitols"] {
        serde_json::Value::Array(a) => a.clone(),
        o @ serde_json::Value::Object(_) => vec![o.clone()],
        _ => vec![],
    };
    for st in &subs {
        if let Some(u) = st["url"].as_str() {
            let lang = st["iso"].as_str().or(st["text"].as_str()).unwrap_or("ca").to_string();
            subtitles.entry(lang).or_default().push(Subtitle { url: u.into(), ext: url_ext(u).unwrap_or_else(|| "vtt".into()), name: st["text"].as_str().map(str::to_string) });
        }
    }
    let img = &media["imatges"];
    let thumbnails: Vec<Thumbnail> = img["url"]
        .as_str()
        .map(|u| Thumbnail { url: u.into(), width: img["amplada"].as_u64().map(|x| x as u32), height: img["alcada"].as_u64().map(|x| x as u32) })
        .into_iter()
        .collect();
    let ts = info["data_emissio"]["utc"].as_str().and_then(unix_from_iso);
    let duration = info["durada"]["milisegons"].as_f64().map(|ms| ms / 1000.0).or_else(|| info["durada"]["text"].as_str().and_then(parse_duration));
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: title.to_string(),
        extractor: "CCMA".into(),
        webpage_url: url.to_string(),
        description: info["descripcio"].as_str().map(super::common::clean_html).filter(|d| !d.is_empty()),
        duration,
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnail: thumbnails.first().map(|t| t.url.clone()),
        thumbnails,
        age_limit: info["codi_etic"]["id"].as_str().and_then(age_limit),
        channel: info["programa"].as_str().map(str::to_string),
        tags: info["tematica"]["text"].as_str().map(str::to_string).into_iter().collect(),
        subtitles,
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(parse("https://www.3cat.cat/3cat/lespot-de-la-marato-de-tv3/video/5630208/"), Some(("video".into(), "5630208".into())));
        assert_eq!(parse("https://www.3cat.cat/3cat/el-consell-de-savis-analitza-el-derbi/audio/943685/"), Some(("audio".into(), "943685".into())));
        assert_eq!(parse("https://www.3cat.cat/tv3/sx3/una-mosca-volava-per-la-llum/video/5759227/"), Some(("video".into(), "5759227".into())));
        assert_eq!(parse("https://www.3cat.cat/3cat/"), None);
    }

    #[test]
    fn helpers() {
        assert_eq!(resolution("720p"), (None, Some(720)));
        assert_eq!(resolution("640x360"), (Some(640), Some(360)));
        assert_eq!(age_limit("CE_TP"), Some(0));
        assert_eq!(age_limit("CE_12"), Some(12));
    }
}
