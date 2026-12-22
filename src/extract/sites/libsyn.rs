//! Libsyn's embed player (`html5-player.libsyn.com/embed/episode/id/<id>/`): the page's `playlistItem` (as in
//! yt-dlp). Libsyn show sites (`<show>.libsyn.com`) are read by `generic` through the RSS feed they name.

use crate::extract::util::{host, html_title, jstr, json_after, parse_duration, path_parts, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

pub fn matches(url: &str) -> bool {
    host(url) == "html5-player.libsyn.com" && episode_id(url).is_some()
}

fn episode_id(url: &str) -> Option<String> {
    let p = path_parts(url);
    let i = p.iter().position(|s| s == "id")?;
    p.get(i + 1).filter(|s| s.chars().all(|c| c.is_ascii_digit())).cloned()
}

/// `Mar 20, 2018` → `20180320`.
fn date(s: &str) -> Option<String> {
    let p: Vec<&str> = s.split([' ', ',']).filter(|x| !x.is_empty()).collect();
    let months = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    let m = months.iter().position(|x| p.first().is_some_and(|w| w.to_ascii_lowercase().starts_with(x)))? + 1;
    Some(format!("{}{m:02}{:02}", p.get(2)?, p.get(1)?.parse::<u32>().ok()?))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = episode_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(&format!("https://html5-player.libsyn.com/embed/episode/id/{id}/"), &[]).await?;
    let d = json_after(&html, "var playlistItem").ok_or_else(|| ExtractError::parse("Libsyn player without episode data"))?;
    let mut formats = Vec::new();
    for (k, fid) in [("media_url_libsyn", "libsyn"), ("media_url", "main"), ("download_link", "download")] {
        let Some(u) = jstr(&d, &[k]) else { continue };
        if formats.iter().any(|f: &Format| f.url == u) {
            continue;
        }
        let ext = url_ext(&u).filter(|e| matches!(e.as_str(), "mp3" | "m4a" | "mp4" | "m4v" | "aac")).unwrap_or_else(|| "mp3".into());
        let video = d["is_video"].as_bool() == Some(true) || matches!(ext.as_str(), "mp4" | "m4v");
        let f = Format::http(fid, &u, &ext);
        formats.push(if video { f } else { f.audio_only(if ext == "mp3" { "mp3" } else { "aac" }) });
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Libsyn gave no media for this episode"));
    }
    Ok(Extracted::Video(Media {
        id,
        title: jstr(&d, &["item_title"]).map(|t| t.trim().to_string()).or_else(|| html_title(&html)).unwrap_or_else(|| "episode".into()),
        extractor: "libsyn".into(),
        webpage_url: jstr(&d, &["permalink_url"]).unwrap_or_else(|| url.to_string()),
        duration: jstr(&d, &["duration"]).and_then(|x| parse_duration(&x)),
        upload_date: jstr(&d, &["release_date"]).and_then(|x| date(&x)),
        thumbnail: jstr(&d, &["thumbnail_url"]),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn links() {
        assert!(super::matches("https://html5-player.libsyn.com/embed/episode/id/6385796/"));
        assert_eq!(super::date("Mar 20, 2018").as_deref(), Some("20180320"));
    }
}
