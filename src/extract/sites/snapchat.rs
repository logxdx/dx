//! Snapchat Spotlight videos (`snapchat.com/spotlight/<id>`, `snapchat.com/@user/spotlight/<id>`): the spotlight's
//! embed page (`/spotlight/<id>/embed`) carries the video link and its details in its React Server Components data.
//! (The full page and profile pages answer 403 to clients without a browser session, so public stories are not read.)

use crate::extract::util::{date_from_unix, host, jnum, jstr, json_at, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

fn spotlight_id(url: &str) -> Option<String> {
    if host(url) != "snapchat.com" {
        return None;
    }
    let p = path_parts(url);
    let id = match p.as_slice() {
        [s, id, ..] if s == "spotlight" => id,
        [u, s, id, ..] if u.starts_with('@') && s == "spotlight" => id,
        _ => return None,
    };
    (id.len() >= 20 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')).then(|| id.clone())
}

pub fn matches(url: &str) -> bool {
    spotlight_id(url).is_some()
}

/// The page's React Server Components payload (`self.__next_f.push([1, "..."])` pieces), decoded and joined.
pub fn next_flight(html: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"self\.__next_f\.push\(\[1,\s*("(?:[^"\\]|\\.)*")\]\)"#).expect("valid regex"));
    re.captures_iter(html).filter_map(|c| serde_json::from_str::<String>(&c[1]).ok()).collect()
}

/// The `video` object (and the `creator` next to it) for spotlight `id` in the flight data.
fn video_data(flight: &str, id: &str) -> Option<(Value, Value)> {
    let marker = format!(r#""video":{{"id":"{id}""#);
    let at = flight.find(&marker)?;
    let video = json_at(flight, at + r#""video":"#.len())?;
    let creator = flight[at..].find(r#""creator":"#).and_then(|i| json_at(flight, at + i + r#""creator":"#.len())).unwrap_or(Value::Null);
    Some((video, creator))
}

/// A string field unless React marks it absent (`$undefined`).
fn field(v: &Value, k: &str) -> Option<String> {
    jstr(v, &[k]).filter(|s| !s.starts_with("$undefined") && !s.trim().is_empty())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = spotlight_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(&format!("https://www.snapchat.com/spotlight/{id}/embed"), &[]).await?;
    let flight = next_flight(&html);
    let (v, creator) = video_data(&flight, &id).ok_or_else(|| ExtractError::unavailable("Snapchat: this Spotlight was removed or is not public"))?;
    let src = field(&v, "videoUrl").ok_or_else(|| ExtractError::unavailable("Snapchat: this Spotlight has no video"))?;
    let user = field(&v, "postingUsername").or_else(|| field(&creator, "username"));
    let name = field(&v, "creatorName").or_else(|| field(&creator, "displayName"));
    let caption = field(&v, "caption");
    let ts = jnum(&v, &["uploadTimestampMs"]).map(|t| (t / 1000.0) as i64);
    let title = caption
        .as_deref()
        .and_then(|c| crate::extract::util::title_from_text(c, 80))
        .unwrap_or_else(|| match &name {
            Some(n) => format!("Spotlight by {n}"),
            None => "Spotlight Snap".into(),
        });
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title,
        extractor: "snapchat:spotlight".into(),
        webpage_url: format!("https://www.snapchat.com/spotlight/{id}"),
        uploader: name,
        uploader_id: user,
        description: caption,
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        view_count: jnum(&v, &["viewCount"]).map(|x| x as u64),
        like_count: jnum(&v, &["likeCount"]).map(|x| x as u64),
        thumbnail: field(&v, "posterUrl"),
        formats: vec![Format::http("mp4", &src, "mp4")],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids() {
        let id = "W7_EDlXWTBiXAEEniNoMPwAAYa2Vxem1yaHViAaEfg0rzAaEfgv7WAAAAAQ";
        assert_eq!(spotlight_id(&format!("https://www.snapchat.com/spotlight/{id}")).as_deref(), Some(id));
        assert_eq!(spotlight_id(&format!("https://www.snapchat.com/@ola_riderkarnal/spotlight/{id}")).as_deref(), Some(id));
        assert_eq!(spotlight_id(&format!("https://www.snapchat.com/spotlight/{id}/embed")).as_deref(), Some(id));
        assert_eq!(spotlight_id("https://www.snapchat.com/spotlight"), None);
        assert_eq!(spotlight_id("https://www.snapchat.com/@someone"), None);
    }

    #[test]
    fn reads_flight_data() {
        let html = r#"<script>self.__next_f.push([1,"5:[\"$\",\"main\",null,{\"children\":[\"$\",\"$L1e\",null,{\"video\":{\"id\":\"ABC123ABC123ABC123ABC\",\"postingUsername\":\"someone\",\"creatorName\":\"Some One\",\"caption\":\"$undefined\",\"uploadTimestampMs\":\"1791530041046\",\"posterUrl\":\"https://p/x.jpg\",\"videoUrl\":\"https://v/x.mp4?a=1\\u0026b=2\",\"viewCount\":17},\"creator\":{\"username\":\"someone\"}}]}]\n"])</script>"#;
        let flight = next_flight(html);
        let (v, c) = video_data(&flight, "ABC123ABC123ABC123ABC").unwrap();
        assert_eq!(field(&v, "videoUrl").as_deref(), Some("https://v/x.mp4?a=1&b=2"));
        assert_eq!(field(&v, "caption"), None);
        assert_eq!(field(&c, "username").as_deref(), Some("someone"));
        assert_eq!(jnum(&v, &["uploadTimestampMs"]), Some(1791530041046.0));
    }
}
