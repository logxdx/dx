//! Beatport track previews (`beatport.com/track/<slug>/<id>`, `pro.beatport.com/...`), as yt-dlp's Beatport
//! extractor: the page's `window.Playables` blob (older pages) or its Next.js data (current pages) give the
//! preview clips. Beatport sits behind Cloudflare; its bot check answers `BLOCKED`.

use super::common::{audio_format, media, next_data, rx};
use crate::extract::util::{find_objects_with, host, jnum, jstr, json_after_re, path_parts};
use crate::extract::{ExtractError, Extracted, Http, Result, Thumbnail};
use serde_json::Value;

fn track(url: &str) -> Option<(String, String)> {
    if !matches!(host(url).as_str(), "beatport.com" | "pro.beatport.com") {
        return None;
    }
    let p = path_parts(url);
    let p = match p.first().map(String::as_str) {
        // Language prefixes (`/de/track/...`).
        Some(l) if l.len() == 2 && p.len() == 4 => &p[1..],
        _ => &p[..],
    };
    match p {
        [t, slug, id] if t == "track" && id.chars().all(|c| c.is_ascii_digit()) => Some((slug.clone(), id.clone())),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    track(url).is_some()
}

fn names(v: &Value, key: &str) -> Vec<String> {
    v[key].as_array().into_iter().flatten().filter_map(|a| jstr(a, &["name"])).collect()
}

/// Title as yt-dlp builds it: `Artist, Artist - Name (Mix)`.
fn title_of(t: &Value) -> String {
    let mut title = format!("{} - {}", names(t, "artists").join(", "), jstr(t, &["name"]).unwrap_or_default());
    if let Some(mix) = jstr(t, &["mix"]).or_else(|| jstr(t, &["mix_name"])) {
        title.push_str(&format!(" ({mix})"));
    }
    title
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (slug, id) = track(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let page = format!("https://www.beatport.com/track/{slug}/{id}");
    let (_, html) = http.get_text(&page, &[]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable(format!("Beatport: no track {id}")),
        _ => e,
    })?;
    let want = id.parse::<u64>().ok();
    if let Some(play) = json_after_re(&html, &rx(r"window\.Playables\s*=")) {
        let t = play["tracks"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|t| t["id"].as_u64() == want)
            .ok_or_else(|| ExtractError::unavailable("Beatport: the page doesn't list this track"))?;
        let mut m = media("beatport", &id, &title_of(t), &page);
        for (ext, info) in t["preview"].as_object().into_iter().flatten() {
            let Some(u) = jstr(info, &["url"]) else { continue };
            let mut f = audio_format(ext, &u, Some(96.0));
            f.ext = ext.clone();
            f.asr = Some(44100);
            m.formats.push(f);
        }
        for (name, info) in t["images"].as_object().into_iter().flatten() {
            if name == "dynamic" {
                continue;
            }
            if let Some(u) = jstr(info, &["url"]) {
                m.thumbnails.push(Thumbnail { url: u, width: jnum(info, &["width"]).map(|x| x as u32), height: jnum(info, &["height"]).map(|x| x as u32) });
            }
        }
        if m.formats.is_empty() {
            return Err(ExtractError::unavailable("Beatport: this track has no preview"));
        }
        return Ok(Extracted::Video(m));
    }
    // The current site: the track object (with `sample_url`) inside the Next.js data.
    let nd = next_data(&html).ok_or_else(|| ExtractError::parse("Beatport: no track data on the page"))?;
    let mut found = Vec::new();
    find_objects_with(&nd, "sample_url", &mut found);
    let t = found
        .into_iter()
        .find(|t| t["id"].as_u64() == want)
        .ok_or_else(|| ExtractError::unavailable("Beatport: the page doesn't list this track"))?;
    let u = jstr(t, &["sample_url"]).ok_or_else(|| ExtractError::unavailable("Beatport: this track has no preview"))?;
    let mut m = media("beatport", &id, &title_of(t), &page);
    let mut f = audio_format("mp3", &u, Some(96.0));
    f.asr = Some(44100);
    m.formats.push(f);
    m.duration = jnum(t, &["length_ms"]).map(|ms| ms / 1000.0);
    m.thumbnail = jstr(t, &["image", "uri"]).or_else(|| jstr(t, &["release", "image", "uri"]));
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(track("https://beatport.com/track/synesthesia-original-mix/5379371"), Some(("synesthesia-original-mix".into(), "5379371".into())));
        assert_eq!(track("https://pro.beatport.com/track/birds-original-mix/4991738").map(|t| t.1), Some("4991738".into()));
        assert_eq!(track("https://www.beatport.com/de/track/birds-original-mix/4991738").map(|t| t.1), Some("4991738".into()));
        assert_eq!(track("https://www.beatport.com/release/x/123"), None);
    }

    #[test]
    fn titles() {
        let t = serde_json::json!({"name": "Birds", "mix": "Original Mix", "artists": [{"name": "Tos"}, {"name": "Middle Milk"}]});
        assert_eq!(title_of(&t), "Tos, Middle Milk - Birds (Original Mix)");
    }
}
