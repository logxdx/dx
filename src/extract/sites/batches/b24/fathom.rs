//! Fathom shared call recordings (`fathom.video/share/<id>`): the page's Inertia props name the HLS playlist.

use super::common::{attributes, search};
use crate::extract::util::{date_from_unix, host, jnum, jstr, path_parts, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

fn share_id(url: &str) -> Option<String> {
    if host(url) != "fathom.video" {
        return None;
    }
    let p = path_parts(url);
    match p.as_slice() {
        [s, id, ..] if s == "share" && !id.is_empty() => Some(id.clone()),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    share_id(url).is_some()
}

fn props(page: &str) -> Option<Value> {
    let tag = search(r#"(<[a-z]+[^>]*\bid="app"[^>]*>)"#, page)?;
    let data = attributes(&tag).remove("data-page")?;
    Some(serde_json::from_str::<Value>(&data).ok()?["props"].clone())
}

fn media(p: &Value, url: &str) -> Result<Media> {
    let call = &p["call"];
    let id = jstr(call, &["id"]).ok_or_else(|| ExtractError::parse("Fathom: no call id"))?;
    let hls = jstr(call, &["video_url"]).ok_or_else(|| ExtractError::unavailable("Fathom: this call has no recording"))?;
    let ts = jstr(call, &["started_at"]).and_then(|t| unix_from_iso(&t));
    Ok(Media {
        title: jstr(p, &["head", "title"]).or_else(|| jstr(call, &["title"])).unwrap_or_else(|| id.clone()),
        id,
        extractor: "Fathom".into(),
        webpage_url: url.to_string(),
        duration: jnum(p, &["duration"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        formats: vec![Format::hls("hls", &hls)],
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    share_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (fin, page) = http.get_text(url, &[]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("Fathom: no such recording"),
        _ => e,
    })?;
    let p = props(&page).ok_or_else(|| {
        if fin.contains("/login") || fin.contains("/users/sign_in") {
            ExtractError::login("Fathom: this recording is only shared with signed-in users (try --cookies)")
        } else {
            ExtractError::parse("Fathom: no page data")
        }
    })?;
    Ok(Extracted::Video(media(&p, url)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(share_id("https://fathom.video/share/G9mkjkspnohVVZ_L5nrsoPycyWcB8y7s").as_deref(), Some("G9mkjkspnohVVZ_L5nrsoPycyWcB8y7s"));
        assert_eq!(share_id("https://fathom.video/"), None);
    }

    #[test]
    fn page() {
        let p = r#"<div id="app" data-page="{&quot;props&quot;:{&quot;head&quot;:{&quot;title&quot;:&quot;Coaching&quot;},&quot;duration&quot;:8125.38,&quot;call&quot;:{&quot;id&quot;:47200596,&quot;started_at&quot;:&quot;2023-11-03T22:01:54.000000Z&quot;,&quot;video_url&quot;:&quot;https://fathom.video/share/x/video.m3u8&quot;}}}"></div>"#;
        let m = media(&props(p).unwrap(), "https://u").unwrap();
        assert_eq!((m.id.as_str(), m.title.as_str()), ("47200596", "Coaching"));
        assert_eq!(m.upload_date.as_deref(), Some("20231103"));
        assert_eq!(m.formats[0].url, "https://fathom.video/share/x/video.m3u8");
    }
}
