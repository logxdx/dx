//! XboxClips / GameClips.io (`xboxclips.com/<gamertag>/<uuid>`, `gameclips.io/...`, the old `video.php?...&vid=`):
//! the clip page's HTML5 player holds the signed MP4 link on Xbox Live's CDN; its JSON-LD (or, on the old layout, the
//! "Recorded / Size / Duration / Views" lines) gives the rest.

use super::common::{html5_formats, re, search};
use crate::extract::util::{date_from_iso, enc, json_ld, jnum, jstr, meta, parse_duration, query_param};
use crate::extract::{ExtractError, Extracted, Http, Media, Result};
use std::sync::OnceLock;

fn clip_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(
        &RE,
        r"^https?://(?:www\.)?(?:xboxclips\.com|gameclips\.io)/(?:video\.php\?.*vid=|[^/]+/)([\da-f]{8}-(?:[\da-f]{4}-){3}[\da-f]{12})",
    )
    .captures(url)
    .map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    clip_id(url).is_some()
}

fn month(m: &str) -> Option<u32> {
    let i = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"]
        .iter()
        .position(|x| m.to_ascii_lowercase().starts_with(x))?;
    Some(i as u32 + 1)
}

/// "26.8 MB" as bytes.
fn parse_size(s: &str) -> Option<u64> {
    let c = regex::Regex::new(r"(?i)([\d.]+)\s*([KMGT]?)i?B").ok()?.captures(s)?;
    let n: f64 = c[1].parse().ok()?;
    let mult = match c[2].to_ascii_uppercase().as_str() {
        "K" => 1e3,
        "M" => 1e6,
        "G" => 1e9,
        "T" => 1e12,
        _ => 1.0,
    };
    Some((n * mult) as u64)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = clip_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let page = if url.contains("/video.php") {
        let tag = query_param(url, "gamertag").unwrap_or_default();
        format!("https://xboxclips.com/{}/{id}", enc(&tag).replace('+', "%20"))
    } else {
        url.split('#').next().unwrap_or(url).to_string()
    };
    let (page, html) = match http.get_text(&page, &[]).await {
        Err(e) if e.code == "NOT_FOUND" => {
            return Err(ExtractError::unavailable("XboxClips: this clip no longer exists"))
        }
        r => r?,
    };
    let mut formats = html5_formats(&page, &html);
    let ld = json_ld(&html).into_iter().find(|v| v["@type"].as_str() == Some("VideoObject"));
    if formats.is_empty() {
        if let Some(u) = ld.as_ref().and_then(|v| jstr(v, &["contentUrl"])) {
            formats.push(crate::extract::Format::http("http", &u, "mp4"));
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("XboxClips: no video on this clip page"));
    }
    let ld = ld.unwrap_or_default();
    for f in &mut formats {
        f.format_id = "http".into();
        f.ext = "mp4".into();
        f.width = jnum(&ld, &["width"]).map(|w| w as u32);
        f.height = jnum(&ld, &["height"]).map(|h| h as u32);
        f.filesize_approx = search(&html, &[r">Size: ([^<]+)<"]).and_then(|s| parse_size(&s));
    }
    let old_date = regex::Regex::new(r">Recorded: (\d{2})-(Jan|Feb|Mar|Apr|May|Ju[nl]|Aug|Sep|Oct|Nov|Dec)-(\d{4})")
        .ok()
        .and_then(|r| r.captures(&html))
        .and_then(|c| Some(format!("{}{:02}{}", &c[3], month(&c[2])?, &c[1])));
    Ok(Extracted::Video(Media {
        title: meta(&html, &["og:title", "twitter:title"]).or_else(|| jstr(&ld, &["name"])).unwrap_or_else(|| id.clone()),
        id,
        extractor: "xboxclips".into(),
        webpage_url: page,
        description: jstr(&ld, &["description"]),
        uploader: jstr(&ld, &["author", "name"]),
        upload_date: old_date.or_else(|| jstr(&ld, &["uploadDate"]).and_then(|d| date_from_iso(&d))),
        timestamp: jstr(&ld, &["uploadDate"]).and_then(|d| crate::extract::util::unix_from_iso(&d)),
        duration: search(&html, &[r">Duration: (\d+) Seconds<"])
            .and_then(|d| d.parse().ok())
            .or_else(|| jstr(&ld, &["duration"]).and_then(|d| parse_duration(&d))),
        view_count: search(&html, &[r">Views: (\d+)<"]).and_then(|v| v.parse().ok()),
        thumbnail: meta(&html, &["og:image"]).or_else(|| jstr(&ld, &["thumbnailUrl", "0"])),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_fields() {
        let id = Some("074a69a9-5faf-46aa-b93b-9909c1720325".to_string());
        assert_eq!(clip_id("http://xboxclips.com/video.php?uid=2533274823424419&gamertag=Iabdulelah&vid=074a69a9-5faf-46aa-b93b-9909c1720325"), id);
        assert_eq!(clip_id("https://gameclips.io/iAbdulElah/074a69a9-5faf-46aa-b93b-9909c1720325"), id);
        assert_eq!(clip_id("https://xboxclips.com/THE%20DOG%20MAN%20229/074a69a9-5faf-46aa-b93b-9909c1720325"), id);
        assert!(!matches("https://xboxclips.com/liljdot424"));
        assert_eq!(parse_size("26.8 MB"), Some(26_800_000));
        assert_eq!(month("Aug"), Some(8));
    }
}
