//! Monster Siren Records (`monster-siren.hypergryph.com/music/<id>`), Hypergryph's music label: the song API gives
//! the audio file and lyrics; the album API the album name, intro and cover.

use super::common::cap;
use crate::extract::util::{jstr, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle};

const API: &str = "https://monster-siren.hypergryph.com/api";

fn song_id(url: &str) -> Option<String> {
    cap(r"^https?://monster-siren\.hypergryph\.com/music/(\d+)", url, "")
}

pub fn matches(url: &str) -> bool {
    song_id(url).is_some()
}

/// Album intro HTML as plain text.
fn clean_html(s: &str) -> String {
    let s = crate::extract::util::regex_cached(r"(?i)<br\s*/?>").map(|r| r.replace_all(s, "\n").into_owned()).unwrap_or_else(|_| s.to_string());
    let s = crate::extract::util::regex_cached(r"<[^>]+>").map(|r| r.replace_all(&s, "").into_owned()).unwrap_or(s);
    crate::extract::util::html_unescape(s.trim())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = song_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let song = http.get_json(&format!("{API}/song/{id}"), &[]).await?;
    if song["code"].as_i64() != Some(0) {
        let msg = jstr(&song, &["msg"]).filter(|m| !m.is_empty());
        return Err(match msg {
            Some(m) => ExtractError::unavailable(format!("Monster Siren: {m}")),
            None => ExtractError::parse("Monster Siren: the API returned an error"),
        });
    }
    let d = &song["data"];
    let src = jstr(d, &["sourceUrl"]).filter(|u| u.starts_with("http")).ok_or_else(|| ExtractError::unavailable("Monster Siren: this song has no audio"))?;
    let ext = url_ext(&src).unwrap_or_else(|| "wav".into());
    let album = match jstr(d, &["albumCid"]) {
        Some(a) => http.get_json(&format!("{API}/album/{a}/detail"), &[]).await.ok(),
        None => None,
    };
    let a = album.as_ref().map(|a| &a["data"]);
    let mut subtitles = std::collections::BTreeMap::new();
    if let Some(l) = jstr(d, &["lyricUrl"]).filter(|u| u.starts_with("http")) {
        let ext = url_ext(&l).unwrap_or_else(|| "lrc".into());
        subtitles.insert("en".to_string(), vec![Subtitle { url: l, ext, name: None }]);
    }
    let artists: Vec<String> = d["artists"].as_array().into_iter().flatten().filter_map(|x| x.as_str().map(str::to_string)).collect();
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(d, &["name"]).unwrap_or_else(|| id.clone()),
        extractor: "monstersiren".into(),
        webpage_url: format!("https://monster-siren.hypergryph.com/music/{id}"),
        uploader: (!artists.is_empty()).then(|| artists.join(", ")),
        description: a.and_then(|a| jstr(a, &["intro"])).map(|s| clean_html(&s)).filter(|s| !s.is_empty()),
        thumbnail: a.and_then(|a| jstr(a, &["coverUrl"])),
        // dx writes `playlist` as the audio file's album tag.
        playlist: a.and_then(|a| jstr(a, &["name"])),
        formats: vec![Format::http(&ext, &src, &ext).audio_only(&ext)],
        subtitles,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn ids() {
        assert_eq!(super::song_id("https://monster-siren.hypergryph.com/music/514562").as_deref(), Some("514562"));
        assert_eq!(super::song_id("https://monster-siren.hypergryph.com/album/8931"), None);
        assert_eq!(super::clean_html("a<br/>b &amp; <i>c</i>"), "a\nb & c");
    }
}
