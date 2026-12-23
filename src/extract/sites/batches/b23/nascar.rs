//! NASCAR Classics (`classics.nascar.com/video/<id>`): full archived races. The page's Next.js data holds the
//! race's HLS manifest, its metadata and the timeline of race events (chapters).

use super::common::{next_data, page, re, set_time};
use crate::extract::util::{jnum, jstr, unix_from_iso};
use crate::extract::{Chapter, ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;
use std::sync::OnceLock;

fn video_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?classics\.nascar\.com/video/([\w~-]+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// The race events as chapters, each ending where the next begins (the last at the end of the race).
fn chapters(content: &Value, duration: Option<f64>) -> Vec<Chapter> {
    let events: Vec<(f64, String)> = content["overlay"]["data"]["timelines"][0]["events"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| {
            let t = jnum(e, &["timestamp"]).or_else(|| jstr(e, &["timestamp"]).and_then(|s| s.parse().ok()))?;
            Some((t, jstr(e, &["name"]).unwrap_or_default()))
        })
        .collect();
    (0..events.len())
        .map(|i| Chapter {
            start_time: events[i].0,
            end_time: events.get(i + 1).map(|n| n.0).or(duration.filter(|d| *d > events[i].0)).unwrap_or(events[i].0),
            title: events[i].1.clone(),
        })
        .collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = page(http, url, "NASCAR Classics").await?;
    let data = next_data(&html).ok_or_else(|| ExtractError::parse("NASCAR Classics: no page data"))?;
    let content = &data["props"]["pageProps"]["contentData"];
    let input = &content["input"];
    let src = jstr(input, &["src"]).filter(|s| s.starts_with("http")).ok_or_else(|| ExtractError::unavailable("NASCAR Classics: no stream for this video"))?;
    let duration = jnum(input, &["duration"]);
    let mut m = Media {
        id: id.clone(),
        title: jstr(input, &["name"]).unwrap_or_else(|| id.clone()),
        extractor: "NascarClassics".into(),
        webpage_url: url.into(),
        description: jstr(input, &["description"]).filter(|d| !d.is_empty()),
        thumbnail: jstr(input, &["thumbnail"]),
        tags: input["settings"]["tags"].as_array().into_iter().flatten().filter_map(|t| t.as_str().map(str::to_string)).collect(),
        chapters: chapters(content, duration),
        formats: vec![Format::hls("hls", &src)],
        ..Default::default()
    };
    set_time(&mut m, jstr(input, &["start_time"]).and_then(|t| unix_from_iso(&t)));
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links_and_chapters() {
        assert_eq!(video_id("https://classics.nascar.com/video/Ka5qGuxzZ~SIvJii7uAC~wszPshklHN").as_deref(), Some("Ka5qGuxzZ~SIvJii7uAC~wszPshklHN"));
        assert!(!matches("https://www.nascar.com/video/abc"));
        let c = json!({"overlay":{"data":{"timelines":[{"events":[{"timestamp":"0","name":"Start"},{"timestamp":60.5,"name":"Lap 2"}]}]}}});
        let ch = chapters(&c, Some(100.0));
        assert_eq!(ch.len(), 2);
        assert_eq!((ch[0].end_time, ch[1].end_time, ch[1].title.as_str()), (60.5, 100.0, "Lap 2"));
    }
}
