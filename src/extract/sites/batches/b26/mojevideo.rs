//! Mojevideo.sk: a video (`mojevideo.sk/video/<hex id>/<slug>.html`); the page's player script names the video's
//! number, link expiry and one hash per quality, from which the file links are built as the site's player does
//! (`securevideos69/<n><suffix>.mp4?md5=<hash>&expires=<t>`).

use super::common::{captures, media, search};
use crate::extract::util::{date_from_unix, html_title, json_ld, jstr, meta, parse_duration, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Result};

const VALID: &str = r"^https?://(?:www\.)?mojevideo\.sk/video/(\w+)/([\w()]+?)\.html";
/// (suffix, extension, quality, note, height), in the order of the page's hash list.
const QUALITIES: [(&str, &str, u32, &str, Option<u32>); 6] = [
    ("", "mp4", 1, "normálna kvalita", None),
    ("_lq", "mp4", 0, "nízka kvalita", None),
    ("_hd", "mp4", 2, "HD-720p", Some(720)),
    ("_fhd", "mp4", 3, "FULL HD-1080p", Some(1080)),
    ("_2k", "mp4", 4, "2K-1440p", Some(1440)),
    ("_4k", "webm", 5, "4K-2160p", Some(2160)),
];

pub fn matches(url: &str) -> bool {
    captures(VALID, url).is_some()
}

/// The file links for the hashes the page lists.
fn formats(num: &str, expires: &str, hashes: &[String]) -> Vec<Format> {
    hashes
        .iter()
        .zip(QUALITIES)
        .map(|(h, (suffix, ext, q, note, height))| {
            let mut f = Format::http(
                &format!("{ext}-{q}"),
                &format!("https://cache01.mojevideo.sk/securevideos69/{num}{suffix}.{ext}?md5={h}&expires={expires}"),
                ext,
            );
            f.preference = Some(q as i32);
            f.format_note = Some(note.into());
            f.height = height;
            f
        })
        .collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let c = captures(VALID, url).ok_or_else(|| ExtractError::unsupported(url))?;
    let id = c[1].clone().unwrap_or_default();
    let (_, html) = http.get_text(url, &[]).await?;
    let num = search(&html, &[r"\bvId\s*=\s*(\d+)"])
        .or_else(|| u64::from_str_radix(&id, 16).ok().map(|n| n.to_string()))
        .ok_or_else(|| ExtractError::parse("Mojevideo: no video number"))?;
    let expires =
        search(&html, &[r#"\bvEx\s*=\s*["'](\d+)"#]).ok_or_else(|| ExtractError::unavailable("Mojevideo: no video on this page"))?;
    let list = search(&html, &[r"(?s)\bvHash\s*=\s*\[(.+?)\]"]).unwrap_or_default();
    let hashes: Vec<String> =
        crate::extract::util::regex_cached(r#"["']([^"']+)["']"#).unwrap().captures_iter(&list).map(|c| c[1].to_string()).collect();
    if hashes.is_empty() {
        return Err(ExtractError::unavailable("Mojevideo: no video on this page"));
    }
    let title = meta(&html, &["og:title"])
        .or_else(|| html_title(&html).map(|t| t.trim_end_matches(" - Mojevideo").to_string()))
        .unwrap_or_else(|| id.clone());
    let mut m = media(&id, &title, "Mojevideo", url, formats(&num, &expires, &hashes));
    m.description = meta(&html, &["og:description", "description"]);
    m.thumbnail = meta(&html, &["og:image"]);
    m.duration = search(&html, &[r"\bvDur\s*=\s*(\d+)"]).and_then(|d| d.parse().ok());
    if let Some(ld) = json_ld(&html).into_iter().find(|v| jstr(v, &["@type"]).as_deref() == Some("VideoObject")) {
        m.duration = jstr(&ld, &["duration"]).and_then(|d| parse_duration(&d)).or(m.duration);
        m.timestamp = jstr(&ld, &["uploadDate"]).and_then(|d| unix_from_iso(&d));
        m.upload_date = m.timestamp.map(date_from_unix);
    }
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_links() {
        let c = captures(VALID, "https://www.mojevideo.sk/video/2feb2/band_maid_onset_(instrumental)_live_zepp_tokyo_(full_hd).html").unwrap();
        assert_eq!(c[1].as_deref(), Some("2feb2"));
        assert_eq!(c[2].as_deref(), Some("band_maid_onset_(instrumental)_live_zepp_tokyo_(full_hd)"));
        assert!(matches("https://www.mojevideo.sk/video/3d17c/chlapci_dobetonovali_sme_mame_hotovo.html"));
        assert!(!matches("https://www.mojevideo.sk/video/3d17c/"));
        let f = formats("250236", "1798027200", &["a".into(), "b".into(), "c".into()]);
        assert_eq!(f.len(), 3);
        assert_eq!(f[1].url, "https://cache01.mojevideo.sk/securevideos69/250236_lq.mp4?md5=b&expires=1798027200");
        assert_eq!(f[2].height, Some(720));
    }
}
