//! Philharmonie de Paris: a concert (`philharmoniedeparis.fr/fr/live/concert/<id>-<slug>`, `live.philharmoniedeparis.fr/
//! concert/<id>`, the `embed`/`embedapp` players, `otoplayer.philharmoniedeparis.fr/fr/embed/<id>`, `pad.philharmonie...`)
//! through the player's config: one HLS for the whole concert, or one per work (a playlist whose entries point back at
//! the page, `#dx-item=<n>`).

use super::common::{captures, item_link, media, split_item};
use crate::extract::util::jstr;
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;

const VALID: &str = r"^https?://(?:live\.philharmoniedeparis\.fr/(?:[Cc]oncert/|embed(?:app)?/|misc/Playlist\.ashx\?id=)|pad\.philharmoniedeparis\.fr/(?:doc/CIMU/|player\.aspx\?id=)|(?:www\.)?philharmoniedeparis\.fr/fr/live/concert/|otoplayer\.philharmoniedeparis\.fr/fr/embed/)(\d+)";

pub fn matches(url: &str) -> bool {
    captures(VALID, url).is_some()
}

/// A concert or a work with its title and HLS links (mobile and desktop, without repeats).
fn entry(src: &Value, id: &str, page: &str) -> Option<Media> {
    let title = jstr(src, &["title"])?;
    let mut urls: Vec<String> = Vec::new();
    for k in ["mobile", "desktop"] {
        if let Some(u) = jstr(src, &["files", k, "file"]).filter(|u| !urls.contains(u)) {
            urls.push(u);
        }
    }
    if urls.is_empty() {
        return None;
    }
    let formats = urls.iter().enumerate().map(|(i, u)| Format::hls(if i == 0 { "hls" } else { "hls-desktop" }, u)).collect();
    let mut m = media(id, &title, "PhilharmonieDeParis", page, formats);
    m.thumbnail = jstr(src, &["thumbnail"]).or_else(|| jstr(src, &["image"]));
    Some(m)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (page, item) = split_item(url);
    let id = captures(VALID, &page).and_then(|c| c[1].clone()).ok_or_else(|| ExtractError::unsupported(url))?;
    let config = http
        .get_json(&format!("https://otoplayer.philharmoniedeparis.fr/fr/config/{id}.json?id={id}&lang=fr-FR"), &[])
        .await
        .map_err(|e| if e.code == "NOT_FOUND" { ExtractError::unavailable("Philharmonie de Paris: no such concert") } else { e })?;
    if let Some(m) = entry(&config, &id, &page) {
        return Ok(Extracted::Video(m));
    }
    let chapters: Vec<(usize, Media)> = config["chapters"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .filter_map(|(i, c)| entry(c, &format!("{id}-{}", i + 1), &page).map(|m| (i + 1, m)))
        .collect();
    if let Some(n) = item.and_then(|i| i.parse::<usize>().ok()) {
        return chapters
            .into_iter()
            .find(|(k, _)| *k == n)
            .map(|(_, m)| Extracted::Video(m))
            .ok_or_else(|| ExtractError::unavailable("Philharmonie de Paris: no such work in this concert"));
    }
    if chapters.is_empty() {
        return Err(ExtractError::unavailable("Philharmonie de Paris: this concert has no stream"));
    }
    let entries = chapters
        .iter()
        .map(|(n, m)| Entry { url: item_link(&page, &n.to_string()), id: Some(m.id.clone()), title: Some(m.title.clone()), ..Default::default() })
        .collect();
    Ok(Extracted::Playlist(Playlist {
        id: id.clone(),
        title: jstr(&config, &["title"]).unwrap_or(id),
        extractor: "PhilharmonieDeParis".into(),
        webpage_url: page,
        uploader: None,
        entries,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_entries() {
        let id = |u: &str| captures(VALID, u).and_then(|c| c[1].clone());
        assert_eq!(id("https://philharmoniedeparis.fr/fr/live/concert/1129666-danses-symphoniques").as_deref(), Some("1129666"));
        assert_eq!(id("http://live.philharmoniedeparis.fr/misc/Playlist.ashx?id=1030324&track=&lang=fr").as_deref(), Some("1030324"));
        assert_eq!(id("https://live.philharmoniedeparis.fr/embedapp/1098406/berlioz.html?lang=fr-FR").as_deref(), Some("1098406"));
        assert_eq!(id("https://otoplayer.philharmoniedeparis.fr/fr/embed/1098406?lang=fr-FR").as_deref(), Some("1098406"));
        assert!(!matches("https://philharmoniedeparis.fr/fr/agenda"));
        let c: Value = serde_json::from_str(r#"{"title":"T","files":{"desktop":{"file":"https://x/01.m3u8"},"mobile":{"file":"https://x/01.m3u8"}}}"#).unwrap();
        assert_eq!(entry(&c, "1", "p").unwrap().formats.len(), 1);
        assert!(entry(&serde_json::json!({"title":"T","files":null}), "1", "p").is_none());
    }
}
