//! Radio Radicale (Italian political archive): a recording page (`radioradicale.it/scheda/<id>[/<slug>]`); its Drupal
//! settings list the player's videos (HLS each, with subtitles). A page with several videos is a playlist whose
//! entries point back at the page (`#dx-item=<n>`). The site may answer with a reCAPTCHA browser check (BLOCKED).

use super::common::{captures, item_link, media, og_title, split_item};
use crate::extract::util::{date_from_unix, json_after, json_ld, jstr, meta, parse_duration, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle};
use serde_json::Value;

const VALID: &str = r"^https?://(?:www\.)?radioradicale\.it/scheda/([0-9]+)";

pub fn matches(url: &str) -> bool {
    captures(VALID, url).is_some()
}

/// The playlist items that have sources.
fn videos(info: &Value) -> Vec<&Value> {
    info["playlist"].as_array().into_iter().flatten().filter(|v| v["sources"].as_array().is_some_and(|a| !a.is_empty())).collect()
}

fn video(v: &Value, id: &str, page: &str) -> Media {
    let formats = v["sources"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| jstr(s, &["src"]))
        .filter(|u| u.starts_with("http"))
        .enumerate()
        .map(|(i, u)| Format::hls(&format!("hls-{i}"), &u))
        .collect();
    let mut m = media(id, &jstr(v, &["title"]).unwrap_or_else(|| id.into()), "RadioRadicale", page, formats);
    for s in v["subtitles"].as_array().into_iter().flatten() {
        let Some(u) = jstr(s, &["src"]).filter(|u| u.starts_with("http")) else { continue };
        let lang = jstr(s, &["srclang"]).unwrap_or_else(|| "und".into());
        let ext = if u.contains(".srt") { "srt" } else { "vtt" };
        m.subtitles.entry(lang).or_default().push(Subtitle { url: u, ext: ext.into(), name: jstr(s, &["label"]) });
    }
    m
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (page, item) = split_item(url);
    let id = captures(VALID, &page).and_then(|c| c[1].clone()).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(&page, &[]).await?;
    if html.contains("<title>Checking your browser") || html.contains("g-recaptcha") && !html.contains("Drupal.settings") {
        return Err(ExtractError::blocked("radioradicale.it"));
    }
    let settings = json_after(&html, "jQuery.extend(Drupal.settings,")
        .or_else(|| crate::extract::util::regex_cached(r"jQuery\.extend\(Drupal\.settings\s*,").ok().and_then(|r| crate::extract::util::json_after_re(&html, &r)))
        .ok_or_else(|| ExtractError::unavailable("Radio Radicale: no player on this page"))?;
    let info = &settings["RRscheda"];
    let vids = videos(info);
    if vids.is_empty() {
        return Err(ExtractError::unavailable("Radio Radicale: this recording has no video"));
    }
    let title = og_title(&html).unwrap_or_else(|| id.clone());
    let ld = json_ld(&html);
    let ld = ld.iter().find(|v| jstr(v, &["uploadDate"]).is_some() || jstr(v, &["duration"]).is_some());
    let fill = |m: &mut Media| {
        m.title = title.clone();
        m.description = meta(&html, &["og:description", "description"]);
        if let Some(ld) = ld {
            m.duration = jstr(ld, &["duration"]).and_then(|d| parse_duration(&d));
            m.timestamp = jstr(ld, &["uploadDate"]).and_then(|d| unix_from_iso(&d));
            m.upload_date = m.timestamp.map(date_from_unix);
            m.thumbnail = jstr(ld, &["thumbnailUrl"]);
        }
    };
    if let Some(n) = item.and_then(|i| i.parse::<usize>().ok()) {
        let v = vids.get(n).ok_or_else(|| ExtractError::unavailable("Radio Radicale: no such item on this page"))?;
        let mut m = video(v, &format!("{id}-{n}"), &page);
        m.title = jstr(v, &["title"]).unwrap_or_else(|| title.clone());
        return Ok(Extracted::Video(m));
    }
    if vids.len() == 1 {
        let mut m = video(vids[0], &id, &page);
        fill(&mut m);
        return Ok(Extracted::Video(m));
    }
    let entries = (0..vids.len())
        .map(|n| Entry {
            url: item_link(&page, &n.to_string()),
            id: Some(format!("{id}-{n}")),
            title: jstr(vids[n], &["title"]),
            ..Default::default()
        })
        .collect();
    Ok(Extracted::Playlist(Playlist { id, title, extractor: "RadioRadicale".into(), webpage_url: page, uploader: None, entries }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_settings() {
        assert!(matches("https://www.radioradicale.it/scheda/471591"));
        assert!(matches("https://www.radioradicale.it/scheda/742783/parlamento-riunito-in-seduta-comune-11a-della-xix-legislatura"));
        assert!(!matches("https://www.radioradicale.it/rubriche"));
        let html = r#"<script>jQuery.extend(Drupal.settings, {"RRscheda":{"luogo":"CAMERA","playlist":[{"title":"A","sources":[{"src":"https://x/a.m3u8"}],"subtitles":[{"src":"https://x/a.vtt","srclang":"it","label":"Italiano"}]},{"title":"B","sources":[]}]}});</script>"#;
        let s = json_after(html, "jQuery.extend(Drupal.settings,").unwrap();
        let v = videos(&s["RRscheda"]);
        assert_eq!(v.len(), 1);
        let m = video(v[0], "1-0", "https://www.radioradicale.it/scheda/1");
        assert_eq!(m.formats.len(), 1);
        assert_eq!(m.subtitles["it"][0].name.as_deref(), Some("Italiano"));
    }
}
