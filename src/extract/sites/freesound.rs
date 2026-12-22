//! Freesound sounds (`freesound.org/people/<user>/sounds/<id>/`): the public previews (MP3 and Ogg, low and high
//! quality), as yt-dlp offers. The original file needs a logged-in download and is not fetched.

use crate::extract::util::{host, html_unescape, meta, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use regex::Regex;
use std::sync::OnceLock;

pub fn matches(url: &str) -> bool {
    let p = path_parts(url);
    host(url) == "freesound.org" && p.len() >= 4 && p[0] == "people" && p[2] == "sounds" && p[3].chars().all(|c| c.is_ascii_digit())
}

fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).expect("valid regex"))
}

/// `July 15th, 2013` → `20130715`.
fn date(html: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let c = re(&RE, r"\b(January|February|March|April|May|June|July|August|September|October|November|December) (\d{1,2})(?:st|nd|rd|th), (\d{4})\b").captures(html)?;
    let months = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
    let m = months.iter().position(|x| *x == &c[1])? + 1;
    Some(format!("{}{m:02}{:02}", &c[3], c[2].parse::<u32>().ok()?))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = path_parts(url)[3].clone();
    let (page_url, html) = http.get_text(url, &[]).await?;
    static DATA: OnceLock<Regex> = OnceLock::new();
    let data = |k: &str| -> Option<String> {
        re(&DATA, r#"\bdata-(mp3|ogg|duration|samplerate)="([^"]+)""#).captures_iter(&html).find(|c| &c[1] == k).map(|c| html_unescape(&c[2]))
    };
    // og:audio is written with the site prefixed to an absolute link.
    let og = meta(&html, &["og:audio"]).map(|u| u.trim_start_matches("https://freesound.org").trim_start_matches("http://freesound.org").to_string());
    let mp3 = data("mp3").or(og).filter(|u| u.starts_with("http")).ok_or_else(|| ExtractError::unavailable("Freesound: no preview for this sound"))?;
    let ogg = data("ogg").filter(|u| u.starts_with("http"));
    let mut formats = Vec::new();
    for (lq, ext, codec, abr_lq, abr_hq) in [(Some(mp3), "mp3", "mp3", 64.0, 128.0), (ogg, "ogg", "vorbis", 80.0, 192.0)] {
        let Some(lq) = lq else { continue };
        let mut f = Format::http(&format!("{ext}-lq"), &lq, ext).audio_only(codec);
        f.abr = Some(abr_lq);
        f.tbr = f.abr;
        formats.push(f);
        if lq.contains("-lq.") {
            let mut f = Format::http(&format!("{ext}-hq"), &lq.replace("-lq.", "-hq."), ext).audio_only(codec);
            f.abr = Some(abr_hq);
            f.tbr = f.abr;
            formats.push(f);
        }
    }
    static DESC: OnceLock<Regex> = OnceLock::new();
    static TAG: OnceLock<Regex> = OnceLock::new();
    let description = re(&DESC, r#"(?s)id=["'](?:soundDescriptionSection|sound_description)["'][^>]*>(.*?)</div>"#)
        .captures(&html)
        .map(|c| super::feed::clean_html(&c[1]))
        .filter(|d| !d.is_empty())
        .or_else(|| meta(&html, &["twitter:description"]));
    let mut tags: Vec<String> = re(&TAG, r#"href="/browse/tags/([^"/]+)/""#).captures_iter(&html).map(|c| html_unescape(&c[1])).collect();
    tags.dedup();
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: meta(&html, &["og:audio:title", "og:title"]).unwrap_or(id),
        extractor: "freesound".into(),
        webpage_url: page_url,
        uploader: meta(&html, &["og:audio:artist"]),
        uploader_id: path_parts(url).get(1).cloned(),
        duration: data("duration").and_then(|d| d.parse().ok()),
        upload_date: date(&html),
        description,
        tags,
        thumbnail: meta(&html, &["og:image"]),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn links_and_dates() {
        assert!(super::matches("https://freesound.org/people/miklovan/sounds/194503/"));
        assert!(!super::matches("https://freesound.org/people/miklovan/"));
        assert_eq!(super::date(r#"<p class="text-grey">July 15th, 2013</p>"#).as_deref(), Some("20130715"));
    }
}
