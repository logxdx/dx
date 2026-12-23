//! Epidemic Sound track previews (`epidemicsound.com/track/<slug>`, `epidemicsound.com/sound-effects/tracks/<uuid>`):
//! the public preview MP3 of the full mix and of each stem.

use crate::extract::util::{date_from_unix, host, jnum, jstr, path_parts, query_param, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};
use serde_json::Value;

/// (is a sound effect, id)
fn parts(url: &str) -> Option<(bool, String)> {
    if host(url) != "epidemicsound.com" {
        return None;
    }
    let p = path_parts(url);
    let ok = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    match p.as_slice() {
        [t, id, ..] if t == "track" && ok(id) => Some((false, id.clone())),
        [s, t, id, ..] if s == "sound-effects" && t == "tracks" && ok(id) => Some((true, id.clone())),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    parts(url).is_some()
}

fn thumb(u: &str) -> Thumbnail {
    let dim = |k: &str| query_param(u, k).and_then(|v| v.parse().ok());
    Thumbnail { url: u.to_string(), width: dim("width"), height: dim("height") }
}

fn media(d: &Value, url: &str) -> Result<Media> {
    let mut formats = Vec::new();
    for (name, s) in d["stems"].as_object().into_iter().flatten() {
        let Some(u) = jstr(s, &["lqMp3Url"]).filter(|u| u.starts_with("http")) else { continue };
        let id = jstr(s, &["stemType"]).unwrap_or_else(|| name.clone());
        let mut f = Format::http(&id, &u, "mp3").audio_only("mp3");
        f.format_note = jstr(s, &["s3TrackId"]).map(|t| format!("track ID {t}"));
        if name != "full" {
            f.preference = Some(-2);
        }
        formats.push(f);
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Epidemic Sound: this track has no preview"));
    }
    let mut thumbs: Vec<String> = ["imageUrl", "cover"].iter().filter_map(|k| jstr(d, &[k])).collect();
    if let Some(base) = jstr(d, &["coverArt", "baseUrl"]).filter(|b| b.starts_with("http")) {
        for s in d["coverArt"]["sizes"].as_object().into_iter().flat_map(|m| m.values()).filter_map(Value::as_str) {
            thumbs.push(format!("{base}{s}"));
        }
    }
    let mut seen = std::collections::HashSet::new();
    thumbs.retain(|t| seen.insert(t.clone()));
    let ts = jstr(d, &["added"]).and_then(|t| unix_from_iso(&t));
    let id = jstr(d, &["id"]).ok_or_else(|| ExtractError::parse("Epidemic Sound: track without id"))?;
    let artists: Vec<String> =
        d["creatives"]["mainArtists"].as_array().into_iter().flatten().filter_map(|a| jstr(a, &["name"])).collect();
    Ok(Media {
        title: jstr(d, &["title"]).unwrap_or_else(|| id.clone()),
        id,
        extractor: "EpidemicSound".into(),
        webpage_url: jstr(d, &["publicSlug"]).map(|s| format!("https://www.epidemicsound.com/track/{s}/")).unwrap_or_else(|| url.to_string()),
        duration: jnum(d, &["length"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        uploader: (!artists.is_empty()).then(|| artists.join(", ")),
        age_limit: (d["isExplicit"].as_bool() == Some(true)).then_some(18),
        tags: d["genres"].as_array().into_iter().flatten().chain(d["moods"].as_array().into_iter().flatten()).filter_map(|g| jstr(g, &["displayTag"])).collect(),
        thumbnails: thumbs.iter().map(|t| thumb(t)).collect(),
        thumbnail: thumbs.first().cloned(),
        formats,
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (sfx, id) = parts(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let api = if sfx {
        format!("https://www.epidemicsound.com/json/track/kosmos-id/{id}")
    } else {
        format!("https://www.epidemicsound.com/json/track/{id}")
    };
    let d = http.get_json(&api, &[]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("Epidemic Sound: no such track"),
        _ => e,
    })?;
    Ok(Extracted::Video(media(&d, url)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(parts("https://www.epidemicsound.com/track/yFfQVRpSPz/"), Some((false, "yFfQVRpSPz".into())));
        assert_eq!(
            parts("https://www.epidemicsound.com/sound-effects/tracks/2f02f54b-9faa-4daf-abac-1cfe9e9cef69/"),
            Some((true, "2f02f54b-9faa-4daf-abac-1cfe9e9cef69".into()))
        );
        assert_eq!(parts("https://www.epidemicsound.com/music/"), None);
    }

    #[test]
    fn parse() {
        let d = serde_json::json!({"id": 148700, "title": "Noplace", "added": "2023-09-11T10:01:22", "length": 237, "publicSlug": "mj8GTTwsZd",
            "stems": {"full": {"stemType": "full", "s3TrackId": 433549, "lqMp3Url": "https://audiocdn/a.mp3"},
                      "bass": {"stemType": "bass", "lqMp3Url": "https://audiocdn/b.mp3"}},
            "coverArt": {"baseUrl": "https://cdn/x/", "sizes": {"S": "3000x3000.jpg?height=300&width=300"}}});
        let m = media(&d, "https://u").unwrap();
        assert_eq!(m.id, "148700");
        assert_eq!(m.upload_date.as_deref(), Some("20230911"));
        assert_eq!(m.formats.len(), 2);
        assert_eq!(m.formats.iter().find(|f| f.format_id == "bass").unwrap().preference, Some(-2));
        assert_eq!(m.thumbnails[0].width, Some(300));
    }
}
