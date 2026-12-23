//! LSM, Latvian public media: a Latvian Radio player embed (`<station>.lsm.lv/<lang>/embed/?id=<n>`,
//! `.../pleijeris/?id=<n>`, `pieci.lv/...`), an LTV embed (`ltv.lsm.lv/embed?c=<token>`, handed to the YouTube or
//! CDN player it wraps) and a REplay programme (`replay.lsm.lv/<lang>/[skaties|klausies/]ieraksts/<ch>/<id>/...`).

use super::common::{clean, item_link, search, split_item};
use super::js::{js_to_json, nuxt_payload};
use crate::extract::util::{date_from_unix, jnum, jstr, query_param, unix_from_iso, url_join};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;

#[derive(Debug, PartialEq)]
enum Kind {
    LrEmbed(String),
    LtvEmbed(String),
    Replay(String),
}

fn kind(url: &str) -> Option<Kind> {
    let url = url.split('#').next().unwrap_or(url);
    let lr = crate::extract::util::regex_cached(
        r"^https?://(?:(?:latvijasradio|lr1|lr2|klasika|lr4|naba|radioteatris)\.lsm|pieci)\.lv/[^/?#]+/(?:pleijeris|embed)/?\?(?:[^#]+&)?(?:show|id)=\d+",
    )
    .ok()?;
    if lr.is_match(url) {
        // The first of `show` / `id` that is a non-zero number.
        let id = ["show", "id"].iter().filter_map(|k| query_param(url, k)).find(|v| v.parse::<u64>().is_ok_and(|n| n > 0))?;
        return Some(Kind::LrEmbed(id));
    }
    if let Some(c) = crate::extract::util::regex_cached(r"^https?://ltv\.lsm\.lv/embed\?(?:[^#]+&)?c=([^#&]+)").ok()?.captures(url) {
        let id = url::form_urlencoded::parse(format!("c={}", &c[1]).as_bytes()).next().map(|(_, v)| v.into_owned())?;
        return Some(Kind::LtvEmbed(id));
    }
    let c = crate::extract::util::regex_cached(r"^https?://replay\.lsm\.lv/[^/?#]+/(?:skaties/|klausies/)?(?:ieraksts|statja)/[^/?#]+/(\d+)").ok()?.captures(url)?;
    Some(Kind::Replay(c[1].to_string()))
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// The player options and the media list of `LR.audio.Player(..., {options}, {media});`.
fn lr_player(page: &str) -> Option<(Value, Value)> {
    let c = crate::extract::util::regex_cached(r"LR\.audio\.Player\s*\([^{]*(\{.*?\}),(\{.*\})\);").ok()?.captures(page)?;
    let player = serde_json::from_str(&js_to_json(&c[1])).unwrap_or(Value::Null);
    let media = serde_json::from_str(&js_to_json(&c[2])).ok()?;
    Some((player, media))
}

/// The recordings in an LR media list: (id, title, formats, duration).
fn lr_items(media: &Value) -> Vec<(String, Option<String>, Vec<Format>, Option<f64>)> {
    let audio_title = |id: &str| -> Option<String> {
        media["audio"].as_array()?.iter().find(|a| jstr(a, &["id"]).is_some_and(|x| x.get(1..) == id.get(1..))).and_then(|a| jstr(a, &["title"]))
    };
    let mut out = Vec::new();
    for key in ["audio", "video"] {
        for item in media[key].as_array().into_iter().flatten() {
            let Some(id) = jstr(item, &["id"]) else { continue };
            let mut formats = Vec::new();
            for s in item["sources"].as_array().into_iter().flatten() {
                let Some(u) = jstr(s, &["file"]).filter(|u| u.starts_with("http")) else { continue };
                if u.contains(".m3u8") {
                    formats.push(Format::hls("hls", &u));
                } else {
                    let ext = crate::extract::util::url_ext(&u).unwrap_or_else(|| "mp3".into());
                    let f = Format::http(&ext, &u, &ext);
                    formats.push(if key == "audio" { f.audio_only(&ext) } else { f });
                }
            }
            super::common::unique_ids(&mut formats);
            let mut title = jstr(item, &["title"]);
            if id.starts_with('v') && title.is_none() {
                title = audio_title(&id).map(|t| format!("{t} - Video Version"));
            }
            out.push((id, title, formats, jnum(item, &["duration"])));
        }
    }
    out
}

async fn lr_embed(http: &Http, url: &str, id: &str, item: Option<String>) -> Result<Extracted> {
    let (_, page) = http.get_text(url, &[]).await?;
    let (player, media) = lr_player(&page).ok_or_else(|| ExtractError::parse("LSM: no player data on the page"))?;
    let thumb = jstr(&player, &["poster"]).map(|p| url_join(url, &p));
    let items = lr_items(&media);
    let one = |(iid, title, formats, duration): (String, Option<String>, Vec<Format>, Option<f64>)| -> Result<Extracted> {
        if formats.is_empty() {
            return Err(ExtractError::unavailable("LSM: no audio for this recording"));
        }
        Ok(Extracted::Video(Media {
            title: title.unwrap_or_else(|| iid.clone()),
            id: iid,
            extractor: "LSMLREmbed".into(),
            webpage_url: url.into(),
            thumbnail: thumb.clone(),
            duration,
            formats,
            ..Default::default()
        }))
    };
    if let Some(item) = item {
        let it = items.into_iter().find(|i| i.0 == item).ok_or_else(|| ExtractError::unavailable("LSM: recording not in this player"))?;
        return one(it);
    }
    if items.len() == 1 {
        return one(items.into_iter().next().unwrap_or_default());
    }
    if items.is_empty() {
        return Err(ExtractError::unavailable("LSM: no recordings in this player"));
    }
    Ok(Extracted::Playlist(Playlist {
        id: id.to_string(),
        title: id.to_string(),
        extractor: "LSMLREmbed".into(),
        webpage_url: url.into(),
        uploader: None,
        entries: items.iter().map(|i| Entry { url: item_link(url, &i.0), id: Some(i.0.clone()), title: i.1.clone(), duration: i.3, uploader: None }).collect(),
    }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (page_url, item) = split_item(url);
    match kind(&page_url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::LrEmbed(id) => lr_embed(http, &page_url, &id, item).await,
        Kind::LtvEmbed(_) => {
            let (_, page) = http.get_text(&page_url, &[]).await?;
            let data = crate::extract::util::json_after(&page, "window.ltvEmbedPayload")
                .or_else(|| {
                    let s = search(&page, &[r"(?s)window\.ltvEmbedPayload\s*=\s*(\{.+?\});\s*</script>"])?;
                    serde_json::from_str(&s).ok()
                })
                .ok_or_else(|| ExtractError::parse("LSM: no embed data on the page"))?;
            match jstr(&data, &["source", "name"]).as_deref() {
                Some("backscreen" | "telia") => {
                    let u = jstr(&data, &["source", "embed_url"]).filter(|u| u.starts_with("http")).ok_or_else(|| ExtractError::parse("LSM: no player link"))?;
                    Ok(Extracted::Url { url: u })
                }
                Some("youtube") => {
                    let id = jstr(&data, &["source", "id"]).ok_or_else(|| ExtractError::parse("LSM: no YouTube id"))?;
                    Ok(Extracted::Url { url: format!("https://www.youtube.com/watch?v={id}") })
                }
                other => Err(ExtractError::unavailable(format!("LSM: unsupported embed type {}", other.unwrap_or("none")))),
            }
        }
        Kind::Replay(id) => {
            let (_, page) = http.get_text(&page_url, &[]).await?;
            let payload = nuxt_payload(&page, "__REPLAY__").ok_or_else(|| ExtractError::parse("LSM: no programme data on the page"))?;
            let data = &payload["data"][0];
            let mi = &data["mediaItem"];
            let ts = jstr(mi, &["aired_at"]).and_then(|t| unix_from_iso(&t));
            let mut m = Media {
                id: id.clone(),
                title: jstr(mi, &["title"]).unwrap_or(id),
                extractor: "LSMReplay".into(),
                webpage_url: page_url.clone(),
                description: jstr(mi, &["lead"]).or_else(|| jstr(mi, &["body"])).and_then(|d| clean(&d)),
                duration: jnum(mi, &["duration"]),
                timestamp: ts,
                upload_date: ts.map(date_from_unix),
                thumbnail: jstr(mi, &["largeThumbnail"]).filter(|u| u.starts_with("http")),
                ..Default::default()
            };
            match jstr(data, &["playback", "type"]).as_deref() {
                Some("playable_audio_lr") => {
                    let u = jstr(data, &["playback", "service", "hls_url"]).ok_or_else(|| ExtractError::unavailable("LSM: no stream"))?;
                    m.formats.push(Format::hls("hls", &u));
                    Ok(Extracted::Video(m))
                }
                Some("embed") => {
                    let u = jstr(data, &["playback", "service", "url"]).ok_or_else(|| ExtractError::unavailable("LSM: no player link"))?;
                    Ok(Extracted::Url { url: url_join(&page_url, &u) })
                }
                other => Err(ExtractError::unavailable(format!("LSM: unsupported playback type {}", other.unwrap_or("none")))),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(kind("https://latvijasradio.lsm.lv/lv/embed/?theme=black&size=16x9&showCaptions=0&id=183522"), Some(Kind::LrEmbed("183522".into())));
        assert_eq!(kind("https://radioteatris.lsm.lv/lv/embed/?id=&show=1270&theme=white&size=16x9"), Some(Kind::LrEmbed("1270".into())));
        assert_eq!(kind("https://lr1.lsm.lv/lv/embed/?id=166557&show=0&theme=white&size=16x9"), Some(Kind::LrEmbed("166557".into())));
        assert_eq!(kind("https://pieci.lv/lv/embed/?id=168896&show=0&theme=white&size=16x9"), Some(Kind::LrEmbed("168896".into())));
        assert_eq!(kind("https://lr1.lsm.lv/lv/pleijeris/?embed=0&id=48205&time=00%3A00&idx=0"), Some(Kind::LrEmbed("48205".into())));
        assert_eq!(kind("https://ltv.lsm.lv/embed?enablesdkjs=1&c=eyJpdiI6In0="), Some(Kind::LtvEmbed("eyJpdiI6In0=".into())));
        assert_eq!(kind("https://replay.lsm.lv/lv/skaties/ieraksts/ltv/311130/4-studija"), Some(Kind::Replay("311130".into())));
        assert_eq!(kind("https://replay.lsm.lv/ru/skaties/statja/ltv/355067/v-kengaragse"), Some(Kind::Replay("355067".into())));
        assert_eq!(kind("https://replay.lsm.lv/lv/ieraksts/ltv/311130/4-studija"), Some(Kind::Replay("311130".into())));
        assert!(!matches("https://www.lsm.lv/raksts/zinas/latvija/x.a1/"));
    }

    #[test]
    fn lr_player_data() {
        let page = r#"<script>LR.audio.Player('#p', {poster: '/img/p.jpg', autoplay: false},{audio: [{id: 'a183522', title: 'Ep 1', duration: 2860, sources: [{file: 'https://x/a.m3u8'}]}], video: [{id: 'v183522', sources: [{file: 'https://x/v.mp4'}]}]});</script>"#;
        let (p, m) = lr_player(page).unwrap();
        assert_eq!(p["poster"], "/img/p.jpg");
        let items = lr_items(&m);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].1.as_deref(), Some("Ep 1"));
        assert_eq!(items[1].1.as_deref(), Some("Ep 1 - Video Version"));
        assert_eq!(items[1].2[0].ext, "mp4");
    }
}
