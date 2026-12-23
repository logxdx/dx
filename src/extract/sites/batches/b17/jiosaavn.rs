//! JioSaavn (`jiosaavn.com`, the old `saavn.com`): songs (`/song/<slug>/<token>`, `/s/song/<lang>/<album>/<slug>/<token>`),
//! podcast episodes (`/shows/<slug>/<token>`), show seasons (`/shows/<slug>/<season>/<token>`), albums, playlists
//! (`/s/playlist/<user>/<slug>/<token>`, `/featured/<slug>/<token>`) and artists, through the web player's
//! `api.php` (`webapi.get`). Audio links come from `song.generateAuthToken` with the item's `encrypted_media_url`,
//! one per bitrate (128 and 320 kbit/s, as yt-dlp asks by default).

use crate::extract::util::{date_from_iso, enc, jstr};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;

const API: &str = "https://www.jiosaavn.com/api.php";
const BITRATES: [&str; 2] = ["128", "320"];

#[derive(Debug, PartialEq)]
enum Kind {
    Song(String),
    Show(String),
    ShowSeason(String, String),
    Album(String),
    Playlist(String),
    Artist(String),
}

fn kind(url: &str) -> Option<Kind> {
    let base = r"^https?://(?:www\.)?(?:jio)?saavn\.com";
    let pats: [(&str, fn(&regex::Captures) -> Kind); 6] = [
        (r"/shows/([^#/?]+)/(\d+)/[^/?#]+", |c| Kind::ShowSeason(c[1].to_string(), c[2].to_string())),
        (r"/shows/[^/?#]+/([^/?#]{11,})/?(?:$|[?#])", |c| Kind::Show(c[1].to_string())),
        (r"(?:/song/[^/?#]+/|/s/song/(?:[^/?#]+/){3})([^/?#]+)", |c| Kind::Song(c[1].to_string())),
        (r"/album/[^/?#]+/([^/?#]+)", |c| Kind::Album(c[1].to_string())),
        (r"/(?:s/playlist/(?:[^/?#]+/){2}|featured/[^/?#]+/)([^/?#]+)", |c| Kind::Playlist(c[1].to_string())),
        (r"/artist/[^/?#]+/([^/?#]+)", |c| Kind::Artist(c[1].to_string())),
    ];
    pats.iter().find_map(|(p, f)| crate::extract::util::regex_cached(&format!("{base}{p}")).ok()?.captures(url).map(|c| f(&c)))
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

async fn call_api(http: &Http, ty: &str, token: &str, params: &str) -> Result<Value> {
    let u = format!("{API}?__call=webapi.get&_format=json&_marker=0&ctx=web6dot0&token={}&type={ty}{params}", enc(token));
    http.get_json(&u, &[]).await
}

fn clean(s: &str) -> String {
    super::common::clean_html(s)
}

/// The item's audio, one format per bitrate.
async fn formats(http: &Http, item: &Value) -> Vec<Format> {
    let Some(enc_url) = jstr(item, &["encrypted_media_url"]).or_else(|| jstr(item, &["more_info", "encrypted_media_url"])) else {
        return vec![];
    };
    let mut out = Vec::new();
    for br in BITRATES {
        let form = [("__call", "song.generateAuthToken"), ("_format", "json"), ("bitrate", br), ("url", enc_url.as_str())];
        let Ok(text) = http.post_form(API, &form, &[]).await else { continue };
        let Ok(d) = serde_json::from_str::<Value>(&text) else { continue };
        let Some(u) = jstr(&d, &["auth_url"]).filter(|u| u.starts_with("http")) else { continue };
        let ty = jstr(&d, &["type"]).unwrap_or_else(|| "mp4".into());
        let (ext, acodec) = match ty.as_str() {
            "mp4" | "m4a" => ("m4a", "aac"),
            "mp3" => ("mp3", "mp3"),
            other => (other, "aac"),
        };
        let mut f = Format::http(br, &u, ext).audio_only(acodec);
        f.abr = br.parse().ok();
        f.tbr = f.abr;
        out.push(f);
    }
    out
}

/// A song's or episode's metadata (yt-dlp's `_extract_song` / `_extract_episode`).
fn media_of(d: &Value, url: &str, extractor: &str) -> Media {
    let mi = &d["more_info"];
    let s = |k: &str| jstr(d, &[k]).or_else(|| jstr(mi, &[k]));
    let mut artists: Vec<String> = Vec::new();
    for a in mi["artistMap"]["primary_artists"].as_array().into_iter().flatten() {
        if let Some(n) = jstr(a, &["name"]) {
            artists.push(n);
        }
    }
    for key in ["primary_artists", "featured_artists"] {
        for a in jstr(d, &[key]).unwrap_or_default().split(", ").filter(|a| !a.is_empty()) {
            artists.push(a.to_string());
        }
    }
    let mut seen = std::collections::HashSet::new();
    artists.retain(|a| seen.insert(a.clone()));
    let id = jstr(d, &["id"]).unwrap_or_default();
    let title = jstr(d, &["song"]).or_else(|| jstr(d, &["title"])).map(|t| clean(&t)).unwrap_or_else(|| id.clone());
    Media {
        id: id.clone(),
        title,
        extractor: extractor.into(),
        webpage_url: jstr(d, &["perma_url"]).unwrap_or_else(|| url.to_string()),
        uploader: (!artists.is_empty()).then(|| artists.join(", ")),
        channel: s("label"),
        channel_id: s("label_id"),
        upload_date: s("release_date").and_then(|r| date_from_iso(&r)),
        duration: jstr(d, &["duration"]).or_else(|| jstr(mi, &["duration"])).and_then(|x| x.parse().ok()),
        description: jstr(mi, &["description"]),
        thumbnail: jstr(d, &["image"]).map(|i| i.replace("150x150", "500x500")),
        view_count: jstr(d, &["play_count"]).and_then(|x| x.parse().ok()),
        tags: s("album").map(|a| clean(&a)).into_iter().collect(),
        ..Default::default()
    }
}

fn entries_of(items: &[Value]) -> Vec<Entry> {
    items
        .iter()
        .filter(|i| jstr(i, &["id"]).is_some())
        .filter_map(|i| {
            Some(Entry {
                url: jstr(i, &["perma_url"])?,
                id: jstr(i, &["id"]),
                title: jstr(i, &["song"]).or_else(|| jstr(i, &["title"])).map(|t| clean(&t)),
                duration: jstr(i, &["duration"]).or_else(|| jstr(&i["more_info"], &["duration"])).and_then(|x| x.parse().ok()),
                uploader: jstr(i, &["primary_artists"]).or_else(|| jstr(i, &["subtitle"])),
            })
        })
        .collect()
}

fn playlist(id: &str, title: Option<String>, extractor: &str, url: &str, entries: Vec<Entry>) -> Extracted {
    Extracted::Playlist(Playlist { id: id.into(), title: title.unwrap_or_else(|| id.into()), extractor: extractor.into(), webpage_url: url.into(), entries, ..Default::default() })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Song(t) => single(http, url, "song", "songs", &t, "jiosaavn:song").await,
        Kind::Show(t) => single(http, url, "episode", "episodes", &t, "jiosaavn:show").await,
        Kind::Album(t) => {
            let d = call_api(http, "album", &t, "").await?;
            let items = d["songs"].as_array().cloned().unwrap_or_default();
            if items.is_empty() && d["title"].is_null() {
                return Err(ExtractError::unavailable("JioSaavn: album not found"));
            }
            Ok(playlist(&t, jstr(&d, &["title"]).map(|x| clean(&x)), "jiosaavn:album", url, entries_of(&items)))
        }
        Kind::Playlist(t) => {
            const N: u64 = 50;
            let first = call_api(http, "playlist", &t, &format!("&p=1&n={N}")).await?;
            let total: u64 = jstr(&first, &["list_count"]).and_then(|c| c.parse().ok()).unwrap_or(0);
            let mut items = first["songs"].as_array().cloned().unwrap_or_default();
            for p in 2..=total.div_ceil(N).min(100) {
                let d = call_api(http, "playlist", &t, &format!("&p={p}&n={N}")).await?;
                items.extend(d["songs"].as_array().cloned().unwrap_or_default());
            }
            Ok(playlist(&t, jstr(&first, &["listname"]).map(|x| clean(&x)), "jiosaavn:playlist", url, entries_of(&items)))
        }
        Kind::Artist(t) => {
            let q = |p: u32| format!("&p={p}&n_song=50&n_album=50&sub_type=&includeMetaTags=&api_version=4&category=alphabetical&sort_order=asc");
            let first = call_api(http, "artist", &t, &q(0)).await?;
            let mut items = Vec::new();
            let mut page = first.clone();
            for p in 1..=100 {
                let songs = page["topSongs"].as_array().cloned().unwrap_or_default();
                if !songs.iter().any(Value::is_object) {
                    break;
                }
                items.extend(songs);
                page = call_api(http, "artist", &t, &q(p)).await?;
            }
            Ok(playlist(&t, jstr(&first, &["name"]).map(|x| clean(&x)), "jiosaavn:artist", url, entries_of(&items)))
        }
        Kind::ShowSeason(show, season) => {
            let pid = format!("{show}-{season}");
            let (_, html) = http.get_text(url, &[]).await?;
            // The page data holds `new Date(...)` values, which aren't JSON.
            let html = crate::extract::util::regex_cached(r"new Date\([^)]*\)").unwrap().replace_all(&html, "null");
            let init = super::common::js_after(&html, r"window\.__INITIAL_DATA__\s*=").ok_or_else(|| ExtractError::parse("JioSaavn: no page data"))?;
            let sv = &init["showView"];
            let show_id = jstr(sv, &["current_id"]).ok_or_else(|| ExtractError::parse("JioSaavn: no show id"))?;
            let mut items = Vec::new();
            for p in 1..=100 {
                let params = format!("&p={p}&show_id={show_id}&season_number={season}&api_version=4&sort_order=desc");
                let u = format!("{API}?__call=show.getAllEpisodes&_format=json&_marker=0&ctx=web6dot0&token={show_id}&type=show{params}");
                let d = http.get_json(&u, &[]).await?;
                let page = d.as_array().cloned().unwrap_or_default();
                if page.is_empty() {
                    break;
                }
                let n = page.len();
                items.extend(page);
                if n < 10 {
                    break;
                }
            }
            Ok(playlist(&pid, jstr(sv, &["show", "title", "text"]), "jiosaavn:show:playlist", url, entries_of(&items)))
        }
    }
}

async fn single(http: &Http, url: &str, ty: &str, key: &str, token: &str, extractor: &str) -> Result<Extracted> {
    let d = call_api(http, ty, token, "").await?;
    let item = d[key][0].clone();
    if !item.is_object() {
        return Err(ExtractError::unavailable(format!("JioSaavn: this {ty} was not found")));
    }
    let mut m = media_of(&item, url, extractor);
    m.formats = formats(http, &item).await;
    if m.formats.is_empty() {
        return Err(ExtractError::unavailable(format!("JioSaavn gave no audio link for this {ty}")));
    }
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds() {
        assert_eq!(kind("https://www.jiosaavn.com/song/leja-re/OQsEfQFVUXk"), Some(Kind::Song("OQsEfQFVUXk".into())));
        assert_eq!(kind("https://www.saavn.com/s/song/hindi/Saathiya/O-Humdum-Suniyo-Re/KAMiazoCblU"), Some(Kind::Song("KAMiazoCblU".into())));
        assert_eq!(kind("https://www.jiosaavn.com/shows/non-food-ways-to-boost-your-energy/XFMcKICOCgc_"), Some(Kind::Show("XFMcKICOCgc_".into())));
        assert_eq!(kind("https://www.jiosaavn.com/shows/talking-music/1/PjReFP-Sguk_"), Some(Kind::ShowSeason("talking-music".into(), "1".into())));
        assert_eq!(kind("https://www.jiosaavn.com/album/96/buIOjYZDrNA_"), Some(Kind::Album("buIOjYZDrNA_".into())));
        assert_eq!(
            kind("https://www.jiosaavn.com/s/playlist/2279fbe391defa793ad7076929a2f5c9/mood-hindi/DVR,pFUOwyXqIp77B1JF,A__"),
            Some(Kind::Playlist("DVR,pFUOwyXqIp77B1JF,A__".into()))
        );
        assert_eq!(kind("https://www.jiosaavn.com/featured/taaza-tunes/Me5RridRfDk_"), Some(Kind::Playlist("Me5RridRfDk_".into())));
        assert_eq!(kind("https://www.jiosaavn.com/artist/krsna-songs/rYLBEve2z3U_"), Some(Kind::Artist("rYLBEve2z3U_".into())));
        assert_eq!(kind("https://www.jiosaavn.com/"), None);
    }

    #[test]
    fn song_meta() {
        let d: Value = serde_json::from_str(
            r#"{"id":"IcoLuefJ","song":"Leja Re","album":"Leja Re","primary_artists":"A, B","featured_artists":"","label":"T-Series","label_id":"34297","release_date":"2018-11-24","perma_url":"https://www.jiosaavn.com/song/leja-re/OQsEfQFVUXk","duration":"205"}"#,
        )
        .unwrap();
        let m = media_of(&d, "", "x");
        assert_eq!(m.title, "Leja Re");
        assert_eq!(m.uploader.as_deref(), Some("A, B"));
        assert_eq!(m.upload_date.as_deref(), Some("20181124"));
        assert_eq!(m.duration, Some(205.0));
    }
}
