//! PornFlip (`pornflip.com/<id>/<slug>`, `/v/<id>`, `/embed/<id>`, `/<id>/sv/<slug>`): the `sv/<id>` page names the
//! stream, a DASH manifest (yt-dlp's shape) or, today, an HLS master in the player's `<source>`.

use super::common::{search, search_html};
use crate::extract::util::{html_unescape, meta, parse_duration, path_parts, unix_from_iso, date_from_unix};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

const RESERVED: &[&str] = &["embed", "sv", "v", "pc", "search", "categories", "channels", "pornstars", "login", "signup", "tags", "videos"];

fn video_id(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    if !matches!(u.host_str()?, "pornflip.com" | "www.pornflip.com") {
        return None;
    }
    let p = path_parts(url);
    let ok = |s: &str| s.len() >= 8 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    let id = match p.as_slice() {
        [k, id, ..] if matches!(k.as_str(), "embed" | "sv" | "v") => id.clone(),
        [id, ..] if !RESERVED.contains(&id.as_str()) => id.clone(),
        _ => return None,
    };
    ok(&id).then_some(id)
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// The stream of a page: (is DASH, manifest URL).
fn stream(html: &str) -> Option<(bool, String)> {
    if let Some(u) = search(html, &[r#""([^"]+userscontent\.net/dash/[0-9]+/manifest\.mpd[^"]*)""#]) {
        return Some((true, html_unescape(&u)));
    }
    search(html, &[r#"<source\b[^>]*\bsrc="([^"]+\.m3u8[^"]*)""#, r#""(https?://[^"]+userscontent\.net/[^"]+\.m3u8[^"]*)""#]).map(|u| (false, html_unescape(&u)))
}

/// `T7M56S` (the page's JSON-LD drops the `P`) or a normal ISO 8601 duration.
fn duration(s: &str) -> Option<f64> {
    let s = s.trim();
    if s.starts_with('T') {
        parse_duration(&format!("P{s}"))
    } else {
        parse_duration(s)
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let page = format!("https://www.pornflip.com/sv/{id}");
    let (page_url, html) = http.get_text(&page, &[]).await?;
    let (dash, manifest) = stream(&html).ok_or_else(|| ExtractError::unavailable(format!("PornFlip: no stream for {id}")))?;
    let mut f = if dash { Format::dash("dash", &manifest) } else { Format::hls("hls", &manifest) };
    f.http_headers.insert("Referer".into(), page_url.clone());
    let title = search_html(&html, &[r#"id="mediaPlayerTitleLink"[^>]*>(.+)</a>"#, r"(?s)<h1[^>]*>(.*?)</h1>"])
        .or_else(|| meta(&html, &["og:title"]))
        .unwrap_or_else(|| id.clone());
    let ts = search(&html, &[r#""uploadDate":\s+"([^"]+)","#]).and_then(|d| unix_from_iso(&d));
    Ok(Extracted::Video(Media {
        id,
        title,
        extractor: "PornFlip".into(),
        webpage_url: page_url,
        description: search(&html, &[r"&p\[summary\]=(.*?)\s*&p"]).map(|d| html_unescape(&d)),
        duration: search(&html, &[r#""duration":\s+"([^"]+)","#]).and_then(|d| duration(&d)),
        view_count: search(&html, &[r#""interactionCount":\s+"([^"]+)""#]).and_then(|v| v.parse().ok()),
        uploader: search_html(&html, &[r#"class="title-chanel"[^>]*>[^<]*<a[^>]*>([^<]+)<"#]),
        like_count: search(&html, &[r#"class="btn btn-up-rating[^>]*>[^<]*<i[^>]*>[^<]*</i>[^>]*<span[^>]*>[^0-9]*([0-9]+)[^<0-9]*<"#]).and_then(|v| v.parse().ok()),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnail: meta(&html, &["og:image"]),
        age_limit: Some(18),
        formats: vec![f],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_streams() {
        assert_eq!(video_id("https://www.pornflip.com/dzv9Mtw1qj2/sv/brazzers-double-dare-two-couples-fucked-jenna-reid-maya-bijou").as_deref(), Some("dzv9Mtw1qj2"));
        assert_eq!(video_id("https://www.pornflip.com/v/IrJEC40i21L").as_deref(), Some("IrJEC40i21L"));
        assert_eq!(video_id("https://www.pornflip.com/Z3jzbChC5-P/sexintaxi-e-sereyna-gomez-czech-naked-couple").as_deref(), Some("Z3jzbChC5-P"));
        assert_eq!(video_id("https://www.pornflip.com/embed/bLcDFxnrZnU").as_deref(), Some("bLcDFxnrZnU"));
        assert!(!matches("https://www.pornflip.com/"));
        assert!(!matches("https://www.pornflip.com/categories"));
        let h = r#"<source src="https://vs34.userscontent.net/uls2/,a.mp4,.urlset/master.m3u8?seclink=x&amp;sectime=1" type="application/x-mpegURL"/>"#;
        assert_eq!(stream(h), Some((false, "https://vs34.userscontent.net/uls2/,a.mp4,.urlset/master.m3u8?seclink=x&sectime=1".into())));
        let d = r#"x = "https://a.userscontent.net/dash/123/manifest.mpd?x=1&amp;y=2";"#;
        assert_eq!(stream(d), Some((true, "https://a.userscontent.net/dash/123/manifest.mpd?x=1&y=2".into())));
        assert_eq!(duration("T7M56S"), Some(476.0));
    }
}
