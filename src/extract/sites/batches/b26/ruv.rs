//! RÚV (Icelandic public broadcaster): a programme episode of the player (`ruv.is/sjonvarp|utvarp|krakkaruv|ungruv/
//! spila/<show>/<series id>/<episode id>`, yt-dlp's RuvSpila) through RÚV's GraphQL API, with HLS (or MP3), subtitles
//! and chapters; and the old archive pages (`ruv.is/sarpurinn/<channel>/<show>/<date>`, `ruv.is/node/<id>`), whose
//! player script names the file. Programmes licensed for Iceland only are refused by the CDN elsewhere.

use super::common::{captures, media, og_title, search_html};
use crate::extract::util::{date_from_unix, jnum, jstr, meta, parse_duration, unix_from_iso};
use crate::extract::{Chapter, ExtractError, Extracted, Format, Http, Media, Result, Subtitle};

const PAGE: &str = r"^https?://(?:www\.)?ruv\.is/(?:sarpurinn/[^/]+|node)/([^/]+(?:/\d+)?)";
const SPILA: &str = r"^https?://(?:www\.)?ruv\.is/(?:(?:sjon|ut)varp|(?:krakka|ung)ruv)/spila/.+/([0-9]+)/([a-z0-9]+)";

pub fn matches(url: &str) -> bool {
    captures(SPILA, url).is_some() || captures(PAGE, url).is_some()
}

fn stream(u: &str) -> Format {
    if u.contains(".m3u8") {
        Format::hls("hls", u)
    } else if u.contains(".mp3") {
        Format::http("mp3", u, "mp3").audio_only("mp3")
    } else {
        Format::http("http", u, crate::extract::util::url_ext(u).as_deref().unwrap_or("mp4"))
    }
}

/// The chapters from the episode's clips (start times; each ends where the next begins).
fn chapters(ep: &serde_json::Value, duration: Option<f64>) -> Vec<Chapter> {
    let starts: Vec<(f64, String)> = ep["clips"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| Some((parse_duration(&jstr(c, &["time"])?)?, jstr(c, &["text"]).unwrap_or_default())))
        .collect();
    (0..starts.len())
        .map(|i| Chapter {
            start_time: starts[i].0,
            end_time: starts.get(i + 1).map(|n| n.0).or(duration).unwrap_or(starts[i].0),
            title: starts[i].1.clone(),
        })
        .collect()
}

async fn spila(http: &Http, url: &str, series: &str, id: &str) -> Result<Media> {
    let q = format!(
        "{{Program(id: {series}){{title image description short_description episodes(id: {{value: \"{id}\"}}) {{rating title duration file image firstrun description clips {{time text}} subtitles {{name value}}}}}}}}"
    );
    // POSTed: RÚV's CDN answers some GET queries with another cached query's result.
    let d = http.post_json("https://www.ruv.is/gql/", &serde_json::json!({ "query": q }), &[]).await?;
    let program = &d["data"]["Program"];
    let ep = program["episodes"]
        .as_array()
        .and_then(|a| a.first())
        .ok_or_else(|| ExtractError::unavailable("RÚV: this episode is no longer in the player"))?;
    let file = jstr(ep, &["file"]).ok_or_else(|| ExtractError::unavailable("RÚV: this episode has no stream"))?;
    let title = jstr(ep, &["title"]).or_else(|| jstr(program, &["title"])).unwrap_or_else(|| id.into());
    let mut m = media(id, &title, "ruv.is:spila", url, vec![stream(&file)]);
    m.description = jstr(ep, &["description"]).or_else(|| jstr(program, &["description"])).or_else(|| jstr(program, &["short_description"]));
    m.timestamp = jstr(ep, &["firstrun"]).and_then(|s| unix_from_iso(&s));
    m.upload_date = m.timestamp.map(date_from_unix);
    m.age_limit = jnum(ep, &["rating"]).map(|r| r as u32);
    m.duration = jnum(ep, &["duration"]);
    m.thumbnail = jstr(ep, &["image"]).or_else(|| jstr(program, &["image"]));
    m.chapters = chapters(ep, m.duration);
    for s in ep["subtitles"].as_array().into_iter().flatten() {
        if let (Some(name), Some(u)) = (jstr(s, &["name"]), jstr(s, &["value"])) {
            m.subtitles.entry(name).or_default().push(Subtitle { url: u, ext: "vtt".into(), name: None });
        }
    }
    Ok(m)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(c) = captures(SPILA, url) {
        let (series, id) = (c[1].clone().unwrap_or_default(), c[2].clone().unwrap_or_default());
        return spila(http, url, &series, &id).await.map(Extracted::Video);
    }
    let display = captures(PAGE, url).and_then(|c| c[1].clone()).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page_url, html) = http.get_text(url, &[]).await?;
    let field = |name: &str| search_html(&html, &[&format!(r#"video\.{name}\s*=\s*"([^"]+)""#), &format!(r"video\.{name}\s*=\s*'([^']+)'")]);
    let src = field("src").ok_or_else(|| ExtractError::unavailable("RÚV: no player on this page"))?;
    let id = search_html(&html, &[r#"<link\b[^>]+\bhref=["']https?://www\.ruv\.is/node/(\d+)"#]).unwrap_or(display);
    let mut m = media(&id, &og_title(&html).unwrap_or_else(|| id.clone()), "Ruv", &page_url, vec![stream(&src)]);
    m.description = meta(&html, &["og:description"]);
    m.thumbnail = meta(&html, &["og:image"]).or_else(|| field("poster"));
    m.timestamp = meta(&html, &["article:published_time"]).and_then(|s| unix_from_iso(&s));
    m.upload_date = m.timestamp.map(date_from_unix);
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_chapters() {
        let c = captures(SPILA, "https://www.ruv.is/sjonvarp/spila/ithrottir/30657/9jcnd4").unwrap();
        assert_eq!((c[1].as_deref(), c[2].as_deref()), (Some("30657"), Some("9jcnd4")));
        assert!(matches("https://www.ruv.is/utvarp/spila/i-ljosi-sogunnar/23795/7hqkre"));
        assert!(matches("https://www.ruv.is/krakkaruv/spila/krakkafrettir/30712/9jbgb0"));
        assert_eq!(captures(PAGE, "http://ruv.is/sarpurinn/ruv-aukaras/fh-valur/20170516").unwrap()[1].as_deref(), Some("fh-valur/20170516"));
        assert_eq!(captures(PAGE, "http://www.ruv.is/node/1151854").unwrap()[1].as_deref(), Some("1151854"));
        assert!(!matches("https://www.ruv.is/frettir"));
        let ep: serde_json::Value = serde_json::from_str(r#"{"clips":[{"time":"00:00:10","text":"A"},{"time":"00:01:00","text":"B"}]}"#).unwrap();
        let ch = chapters(&ep, Some(100.0));
        assert_eq!((ch[0].start_time, ch[0].end_time, ch[1].end_time), (10.0, 60.0, 100.0));
    }
}
