//! Amara (`amara.org/[<lang>/]videos/<id>/...`): the public API (`api/videos/<id>/`) names the video's source and its
//! published subtitle languages (each offered as JSON, SRT and WebVTT). A YouTube or Vimeo source is read by dx's
//! own YouTube / Vimeo extractor, keeping Amara's title and subtitles; any other source is the file itself.

use crate::extract::util::{date_from_unix, path_parts, unix_from_iso};
use crate::extract::sites::{vimeo, youtube};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle};
use serde_json::Value;
use std::collections::BTreeMap;

fn video_id(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    if !matches!(u.host_str()?, "amara.org" | "www.amara.org") {
        return None;
    }
    let p = path_parts(url);
    let word = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || c == '_');
    let id = match p.as_slice() {
        [v, id, ..] if v == "videos" => id,
        [lang, v, id, ..] if v == "videos" && word(lang) => id,
        _ => return None,
    };
    word(id).then(|| id.clone())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// The record of video `id` in an `api/videos/` listing.
fn find_in_listing(list: &Value, id: &str) -> Option<Value> {
    list["objects"].as_array()?.iter().find(|o| o["id"].as_str() == Some(id)).cloned()
}

fn subtitles(meta: &Value) -> BTreeMap<String, Vec<Subtitle>> {
    let mut out: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for l in meta["languages"].as_array().into_iter().flatten() {
        let Some(uri) = l["subtitles_uri"].as_str().filter(|u| u.starts_with("http")) else { continue };
        if l["published"].as_bool() != Some(true) {
            continue;
        }
        let code = l["code"].as_str().filter(|c| !c.is_empty()).unwrap_or("en").to_string();
        let list = out.entry(code).or_default();
        for f in ["json", "srt", "vtt"] {
            let mut u = url::Url::parse(uri).expect("checked above");
            let pairs: Vec<(String, String)> = u.query_pairs().filter(|(k, _)| k != "format").map(|(k, v)| (k.into_owned(), v.into_owned())).collect();
            u.query_pairs_mut().clear().extend_pairs(pairs).append_pair("format", f);
            list.push(Subtitle { url: u.to_string(), ext: f.into(), name: l["name"].as_str().map(str::to_string) });
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let meta = match http.get_json(&format!("https://amara.org/api/videos/{id}/?format=json"), &[]).await {
        Ok(m) => m,
        // Anonymous clients get a video's own record only for some videos now; the public listing still carries
        // the same records for the site's recent public videos.
        Err(e) if matches!(e.code, "NOT_FOUND" | "HTTP_FORBIDDEN") => {
            let list = http.get_json("https://amara.org/api/videos/?format=json&limit=100", &[]).await?;
            find_in_listing(&list, &id).ok_or_else(|| {
                ExtractError::login(format!("Amara: video {id} is not public to anonymous clients (its API record needs an Amara account)"))
            })?
        }
        Err(e) => return Err(e),
    };
    let title = meta["title"].as_str().map(str::to_string).ok_or_else(|| ExtractError::unavailable(format!("Amara: video {id} not found")))?;
    let source = meta["all_urls"][0].as_str().map(str::to_string).ok_or_else(|| ExtractError::unavailable("Amara: the video has no source"))?;
    let subs = subtitles(&meta);
    let ts = meta["created"].as_str().and_then(unix_from_iso);
    let inner = if youtube::matches(&source) {
        Some(youtube::extract(http, &source).await?)
    } else if vimeo::matches(&source) {
        Some(vimeo::extract(http, &source).await?)
    } else {
        None
    };
    let mut m = match inner {
        Some(Extracted::Video(m)) => m,
        Some(other) => return Ok(other),
        None => {
            let ext = crate::extract::util::url_ext(&source).unwrap_or_else(|| "mp4".into());
            let f = if ext == "m3u8" { Format::hls("hls", &source) } else { Format::http("source", &source, &ext) };
            Media {
                id: id.clone(),
                extractor: "Amara".into(),
                webpage_url: url.to_string(),
                description: meta["description"].as_str().filter(|d| !d.is_empty()).map(str::to_string),
                thumbnail: meta["thumbnail"].as_str().map(str::to_string),
                duration: meta["duration"].as_f64(),
                timestamp: ts,
                upload_date: ts.map(date_from_unix),
                formats: vec![f],
                ..Default::default()
            }
        }
    };
    m.title = title;
    for (lang, list) in subs {
        m.subtitles.entry(lang).or_default().extend(list);
    }
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links_and_subtitles() {
        assert_eq!(video_id("https://amara.org/en/videos/jVx79ZKGK1ky/info/why-jury-trials-are-becoming-less-common/?tab=video").as_deref(), Some("jVx79ZKGK1ky"));
        assert_eq!(video_id("https://amara.org/videos/s8KL7I3jLmh6/").as_deref(), Some("s8KL7I3jLmh6"));
        assert!(!matches("https://amara.org/en/teams/"));
        let m = json!({"languages": [
            {"code": "en", "published": true, "subtitles_uri": "https://amara.org/api/videos/x/languages/en/subtitles/?format=json"},
            {"code": "fr", "published": false, "subtitles_uri": "https://amara.org/api/videos/x/languages/fr/subtitles/"}]});
        let s = subtitles(&m);
        assert_eq!(s.len(), 1);
        assert_eq!(s["en"].len(), 3);
        assert_eq!(s["en"][1].url, "https://amara.org/api/videos/x/languages/en/subtitles/?format=srt");
        let list = json!({"objects": [{"id": "a", "title": "A"}, {"id": "fTligDVZE8Sj", "title": "Nick Winter Bumpers"}]});
        assert_eq!(find_in_listing(&list, "fTligDVZE8Sj").unwrap()["title"], "Nick Winter Bumpers");
    }
}
