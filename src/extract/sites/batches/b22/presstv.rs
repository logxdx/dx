//! Press TV articles (`presstv.ir/<section>/<y>/<m>/<d>/<id>/<slug>`, now served from `presstv.co.uk`), as yt-dlp's
//! PressTV: today the page's player names a Wowza HLS link (`file:"...playlist.m3u8"`); the old pages' hidden
//! `inpPlayback` input gave a file name the four MP4 renditions were built from.

use super::common::{rx, search};
use crate::extract::util::{html_title, meta};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

struct Parts {
    id: String,
    date: String,
}

fn parts(url: &str) -> Option<Parts> {
    let c = rx(r"^https?://(?:www\.)?presstv\.(?:ir|co\.uk)/[^/]+/(\d+)/(\d+)/(\d+)/(\d+)(?:/([^/?#]+))?").captures(url)?;
    let n = |i: usize| c[i].parse::<u32>().unwrap_or(0);
    Some(Parts { id: c[4].to_string(), date: format!("{:04}{:02}{:02}", n(1), n(2), n(3)) })
}

pub fn matches(url: &str) -> bool {
    parts(url).is_some()
}

/// The four MP4 renditions yt-dlp builds from an `inpPlayback` value (`/.../name.mp4`).
fn legacy_formats(playback: &str) -> Vec<Format> {
    let stem = playback.strip_suffix(".mp4").unwrap_or(playback);
    [(180, "_low200.mp4"), (360, "_low400.mp4"), (720, "_low800.mp4"), (1080, ".mp4")]
        .iter()
        .map(|(h, ext)| {
            let mut f = Format::http(&format!("{h}p"), &format!("http://192.99.219.222:82/presstv{stem}{ext}"), "mp4");
            f.height = Some(*h);
            f
        })
        .collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let p = parts(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (final_url, page) = http.get_text(url, &[]).await?;
    let mut formats = Vec::new();
    if let Some(m3u8) = search(&page, &[r#"\bfile\s*:\s*["'](https?://[^"']+\.m3u8[^"']*)"#]) {
        formats.push(Format::hls("hls", &m3u8));
    } else if let Some(pb) = search(&page, &[
        r#"<input[^>]+(?:name|id)=["']?inpPlayback["']?[^>]+value=["']([^"']+)"#,
        r#"<input[^>]+value=["']([^"']+)["'][^>]+(?:name|id)=["']?inpPlayback"#,
    ]) {
        formats = legacy_formats(&pb);
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Press TV: this article has no video"));
    }
    let title = meta(&page, &["title", "og:title"])
        .or_else(|| html_title(&page))
        .map(|t| t.trim().trim_start_matches("PressTV-").trim().to_string())
        .unwrap_or_else(|| p.id.clone());
    Ok(Extracted::Video(Media {
        id: p.id,
        title,
        extractor: "presstv".into(),
        webpage_url: final_url,
        description: meta(&page, &["og:description", "description"]).map(|d| d.trim().to_string()),
        thumbnail: meta(&page, &["og:image"]).or_else(|| search(&page, &[r#"<video[^>]+poster=["']?([^"'\s>]+)"#]).map(|u| crate::extract::util::abs_url(&u))),
        upload_date: Some(p.date),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        let p = parts("http://www.presstv.ir/Detail/2016/04/09/459911/Australian-sewerage-treatment-facility-/").unwrap();
        assert_eq!((p.id.as_str(), p.date.as_str()), ("459911", "20160409"));
        assert!(matches("https://www.presstv.co.uk/Detail/2026/11/16/780838/iran-unveils-new-underground-missile-facility"));
        assert!(!matches("https://www.presstv.ir/"));
        let f = legacy_formats("/2016/04/09/x.mp4");
        assert_eq!(f[0].url, "http://192.99.219.222:82/presstv/2016/04/09/x_low200.mp4");
        assert_eq!(f[3].height, Some(1080));
    }
}
