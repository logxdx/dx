//! DAM★とも (clubdam.com) karaoke: videos (`/app/damtomo/[SP/]karaokeMovie/StreamingDkm.do?karaokeMovieId=<id>`) and
//! recordings (`/karaokePost/StreamingKrk.do?karaokeContributeId=<id>`): the page gives the song, singer and counts,
//! the stream XML the HLS link. The pages are Shift_JIS, which dx can't decode without a codec table: Japanese
//! fields that don't come through cleanly are left out and the title falls back to the id.

use super::common::cap;
use crate::extract::util::html_unescape;
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

struct Kind {
    id: String,
    page: String,
    xml: String,
    name: &'static str,
}

fn kind(url: &str) -> Option<Kind> {
    if let Some(id) = cap(r"^https?://(?:www\.)?clubdam\.com/app/damtomo/(?:SP/)?karaokeMovie/StreamingDkm\.do\?karaokeMovieId=(\d+)", url, "") {
        return Some(Kind {
            page: format!("https://www.clubdam.com/app/damtomo/karaokeMovie/StreamingDkm.do?karaokeMovieId={id}"),
            xml: format!("https://www.clubdam.com/app/damtomo/karaokeMovie/GetStreamingDkmUrlXML.do?movieSelectFlg=2&karaokeMovieId={id}"),
            name: "damtomo:video",
            id,
        });
    }
    let id = cap(r"^https?://(?:www\.)?clubdam\.com/app/damtomo/(?:SP/)?karaokePost/StreamingKrk\.do\?karaokeContributeId=(\d+)", url, "")?;
    Some(Kind {
        page: format!("https://www.clubdam.com/app/damtomo/karaokePost/StreamingKrk.do?karaokeContributeId={id}"),
        xml: format!("https://www.clubdam.com/app/damtomo/karaokePost/GetStreamingKrkUrlXML.do?karaokeContributeId={id}"),
        name: "damtomo:record",
        id,
    })
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// The `<p|div class="X">value</p|div>` fields of the page, as text; values garbled by the charset are dropped.
fn field(html: &str, class: &str) -> Option<String> {
    let re = crate::extract::util::regex_cached(&format!(r#"(?s)<(?:p|div)\s+class="{}">(.+?)</(?:p|div)>"#, regex::escape(class))).ok()?;
    let v = re.captures(html)?[1].to_string();
    let v = crate::extract::util::regex_cached(r"<[^>]+>").ok()?.replace_all(&v, " ").into_owned();
    let v = html_unescape(&v.split_whitespace().collect::<Vec<_>>().join(" "));
    (!v.is_empty() && !v.contains('\u{fffd}')).then_some(v)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let k = kind(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (final_url, html) = http.get_text(&k.page, &[]).await.map_err(|e| {
        if e.code == "HTTP_STATUS" && e.message.contains("503") {
            ExtractError::unavailable("DAM★とも is under maintenance (503); try again later")
        } else {
            e
        }
    })?;
    if final_url == "https://www.clubdam.com/sorry/" {
        return Err(ExtractError::new("RATE_LIMITED", "DAM★とも: you are rate-limited; try again later"));
    }
    let (_, xml) = http.get_text(&k.xml, &[]).await?;
    let m3u8 = cap(r"<(?:\w+:)?streamingUrl>\s*([^<\s]+)\s*</", &xml, "").ok_or_else(|| ExtractError::unavailable("DAM★とも: no stream for this video"))?;
    let num = |c: &str| field(&html, c).and_then(|v| cap(r"(\d+)", &v, "")).and_then(|n| n.parse().ok());
    let title = field(&html, "song_title").unwrap_or_else(|| format!("DAM★とも {}", k.id));
    let uploader = field(&html, "user_name").map(|u| u.trim_end_matches("さん").trim().to_string());
    let date = field(&html, "date").and_then(|d| cap(r"(\d{4}/\d{2}/\d{2})", &d, "")).map(|d| d.replace('/', ""));
    Ok(Extracted::Video(Media {
        id: k.id.clone(),
        title,
        extractor: k.name.into(),
        webpage_url: url.to_string(),
        uploader,
        uploader_id: cap(r#"<a href="https://www\.clubdam\.com/app/damtomo/member/info/Profile\.do\?damtomoId=([^"]+)""#, &html, ""),
        description: cap(r#"(?m)<div id="public_comment">\s*<p>\s*([^<]*?)\s*</p>"#, &html, "").filter(|d| !d.is_empty() && !d.contains('\u{fffd}')),
        upload_date: date,
        view_count: num("audience"),
        like_count: num("nice"),
        formats: vec![Format::hls("hls", &html_unescape(&m3u8))],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parsing() {
        let k = kind("https://www.clubdam.com/app/damtomo/karaokeMovie/StreamingDkm.do?karaokeMovieId=2414316").unwrap();
        assert_eq!((k.id.as_str(), k.name), ("2414316", "damtomo:video"));
        let k = kind("https://www.clubdam.com/app/damtomo/SP/karaokePost/StreamingKrk.do?karaokeContributeId=27376862").unwrap();
        assert_eq!((k.id.as_str(), k.name), ("27376862", "damtomo:record"));
        assert!(k.xml.ends_with("karaokeContributeId=27376862"));
        assert!(!matches("https://www.clubdam.com/app/damtomo/"));
        let html = r#"<p class="song_title">Song <b>A</b></p><div class="audience">再生 12 回</div><p class="bad">x\u{fffd}y</p>"#.replace("\\u{fffd}", "\u{fffd}");
        assert_eq!(field(&html, "song_title").as_deref(), Some("Song A"));
        assert_eq!(field(&html, "audience").as_deref(), Some("再生 12 回"));
        assert_eq!(field(&html, "bad"), None);
    }
}
