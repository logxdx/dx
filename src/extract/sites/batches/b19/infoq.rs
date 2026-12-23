//! InfoQ presentations (`infoq.com/presentations/<slug>`, `infoq.com/<lang>/presentations/<slug>`): the page's
//! CloudFront-signed MP4 and, when the page offers it, the MP3 of the talk.

use super::common::{search, search_html};
use crate::extract::util::{enc, html_title, html_unescape, host, meta, parse_duration, path_parts, url_join};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn video_id(url: &str) -> Option<String> {
    if host(url) != "infoq.com" || url::Url::parse(url).ok()?.host_str()?.starts_with("m.") {
        return None;
    }
    let p = path_parts(url);
    (p.len() >= 2).then(|| p.last().cloned()).flatten()
}

/// The CloudFront signing query (`Policy`, `Signature`, `Key-Pair-Id`) the page carries.
fn cf_auth(html: &str) -> Option<String> {
    let get = |name: &str| search(html, &[&format!(r"InfoQConstants\.{name}\s*=\s*'([^']+)'")]);
    Some(format!("Policy={}&Signature={}&Key-Pair-Id={}", enc(&get("scp")?), enc(&get("scs")?), enc(&get("sck")?)))
}

fn with_query(url: &str, q: &str) -> String {
    format!("{url}{}{q}", if url.contains('?') { '&' } else { '?' })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page, html) = http.get_text(url, &[]).await?;
    let auth = cf_auth(&html);
    let mut formats = Vec::new();
    if let (Some(v), Some(q)) = (search(&html, &[r"P\.s\s*=\s*'([^']+)'"]), auth.as_deref()) {
        // The talk's MP4 carries its sound (H.264 + AAC); the MP3 is the audio-only alternative.
        let mut f = Format::http("http_video", &with_query(&v, q), "mp4").header("Referer", "https://www.infoq.com/");
        f.vcodec = Some("avc1".into());
        f.acodec = Some("mp4a.40.2".into());
        formats.push(f);
    }
    if let (Some(file), Some(q)) = (
        search(&html, &[r#"(?s)id="mp3Form".*?<input[^>]+name="filename"[^>]+value="([^"]+)""#]),
        auth.as_deref(),
    ) {
        let a = with_query(&url_join("http://ress.infoq.com/downloads/mp3downloads/", &html_unescape(&file)), q);
        // The MP3 is sometimes missing although the page links it.
        if http.probe(&a, &[]).await.is_ok() {
            formats.push(Format::http("http_audio", &a, "mp3").audio_only("mp3"));
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("InfoQ: no video on this page"));
    }
    let title = html_title(&html).map(|t| t.trim_end_matches(" - InfoQ").trim().to_string()).unwrap_or_else(|| id.clone());
    Ok(Extracted::Video(Media {
        id,
        title,
        extractor: "InfoQ".into(),
        webpage_url: page,
        description: meta(&html, &["description"]).map(|d| html_unescape(&d)),
        duration: search_html(&html, &[r#"class="actions__right"><span>([\d:]+)</span>"#]).and_then(|d| parse_duration(&d)),
        thumbnail: meta(&html, &["og:image"]),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_signing() {
        assert_eq!(video_id("http://www.infoq.com/presentations/A-Few-of-My-Favorite-Python-Things").as_deref(), Some("A-Few-of-My-Favorite-Python-Things"));
        assert_eq!(video_id("http://www.infoq.com/fr/presentations/changez-avis-sur-javascript/").as_deref(), Some("changez-avis-sur-javascript"));
        assert!(video_id("https://www.infoq.com/presentations").is_none());
        assert!(video_id("https://example.com/presentations/x").is_none());
        let h = "InfoQConstants.scp = 'eyJ+a=';\nInfoQConstants.scs = 'Ab~c';\nInfoQConstants.sck = 'APKA';";
        assert_eq!(cf_auth(h).as_deref(), Some("Policy=eyJ%2Ba%3D&Signature=Ab%7Ec&Key-Pair-Id=APKA"));
        assert_eq!(with_query("https://v/a.mp4", "x=1"), "https://v/a.mp4?x=1");
    }
}
