//! PokerGO (`pokergo.com/videos/<id>`, `pokergo.com/collections/<id>`): the subscriber API gives a video's JW Player
//! media (handed to dx's JW Player extractor under PokerGO's title, description and thumbnails) or a collection's
//! videos. The API wants a subscriber's sign-in token; yt-dlp gets it with a password login, which dx doesn't do, so
//! without an accepted sign-in (`--cookies`) the answer is LOGIN_REQUIRED.

use super::common::rx;
use crate::extract::sites::jwplayer;
use crate::extract::util::{jnum, jstr, ju64};
use crate::extract::{Entry, ExtractError, Extracted, Http, Playlist, Result, Thumbnail};

const PROPERTY: &str = "1dfb3940-7d53-4980-b0b0-f28b369a000d";

#[derive(Debug, PartialEq)]
enum Kind {
    Video(String),
    Collection(String),
}

fn kind(url: &str) -> Option<Kind> {
    let c = rx(r"^https?://(?:www\.)?pokergo\.com/(videos|collections)/([^&$#/?]+)").captures(url)?;
    let id = c[2].to_string();
    Some(if &c[1] == "videos" { Kind::Video(id) } else { Kind::Collection(id) })
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn login(e: ExtractError) -> ExtractError {
    if e.code == "HTTP_FORBIDDEN" {
        ExtractError::login("PokerGO: subscriber sign-in required (dx has no site login; --cookies from a signed-in browser may work)")
    } else {
        e
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let api = format!("https://api.pokergo.com/v2/properties/{PROPERTY}");
    let h = [("Origin", "https://www.pokergo.com"), ("Referer", "https://www.pokergo.com/")];
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Video(id) => {
            let d = http.get_json(&format!("{api}/videos/{id}"), &h).await.map_err(login)?;
            let d = &d["data"];
            let src = jstr(d, &["source"]).ok_or_else(|| ExtractError::unavailable("PokerGO: no media for this video"))?;
            let got = jwplayer::extract(http, &format!("https://cdn.jwplayer.com/v2/media/{src}")).await?;
            let Extracted::Video(mut m) = got else { return Ok(got) };
            m.webpage_url = url.to_string();
            m.extractor = "PokerGo".into();
            if let Some(t) = jstr(d, &["title"]) {
                m.title = t;
            }
            m.description = jstr(d, &["description"]).or(m.description);
            m.duration = jnum(d, &["duration"]).or(m.duration);
            let thumbs: Vec<Thumbnail> = d["images"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|i| Some(Thumbnail { url: jstr(i, &["url"])?, width: ju64(i, &["width"]).map(|x| x as u32), height: ju64(i, &["height"]).map(|x| x as u32) }))
                .collect();
            if !thumbs.is_empty() {
                m.thumbnails = thumbs;
            }
            let series = d["show_tags"].as_array().into_iter().flatten().find(|t| jstr(t, &["video_id"]).as_deref() == Some(&id));
            if let Some(s) = series {
                m.channel = jstr(s, &["tag", "name"]);
            }
            Ok(Extracted::Video(m))
        }
        Kind::Collection(id) => {
            let d = http.get_json(&format!("{api}/collections/{id}?include=entities"), &h).await.map_err(login)?;
            let entries = d["data"]["collection_video"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| jstr(v, &["id"]))
                .map(|v| Entry { url: format!("https://www.pokergo.com/videos/{v}"), id: Some(v), ..Default::default() })
                .collect();
            Ok(Extracted::Playlist(Playlist {
                id: id.clone(),
                title: jstr(&d, &["data", "title"]).unwrap_or(id),
                extractor: "PokerGoCollection".into(),
                webpage_url: url.into(),
                uploader: None,
                entries,
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(kind("https://www.pokergo.com/videos/2a70ec4e-4a80-414b-97ec-725d9b72a7dc"), Some(Kind::Video("2a70ec4e-4a80-414b-97ec-725d9b72a7dc".into())));
        assert_eq!(kind("https://www.pokergo.com/collections/19ffe481-5dae-481a-8869-75cc0e3c4700"), Some(Kind::Collection("19ffe481-5dae-481a-8869-75cc0e3c4700".into())));
        assert!(kind("https://www.pokergo.com/").is_none());
        assert_eq!(login(ExtractError::new("HTTP_FORBIDDEN", "x")).code, "LOGIN_REQUIRED");
    }
}
