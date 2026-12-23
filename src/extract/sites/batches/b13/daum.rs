//! Daum tvpot (`tvpot.daum.net`): videos (`/v/<vid>`, the old `videofarm` Flash player link) and clips
//! (`/clip/ClipView.do?clipid=<n>`) are Kakao TV clips, handed to the Kakao extractor; a playlist
//! (`/mypot/View.do?playlistid=<n>`) or a user's channel (`/mypot/View.do?ownerid=<id>`) lists its clips through the
//! tvpot JSON API. A list link that also names a `clipid` gives the list, as yt-dlp does by default. tvpot itself has
//! been shut down, so the list API may no longer answer.

use super::common::cap;
use crate::extract::util::{jstr, query_param};
use crate::extract::{Entry, ExtractError, Extracted, Http, Playlist, Result};

const KAKAO_EMBED: &str = "https://tv.kakao.com/embed/player/cliplink/";

enum Kind {
    Video(String),
    Clip(String),
    Playlist(String),
    User(String),
}

fn kind(url: &str) -> Option<Kind> {
    let host = r"^https?://(?:m\.)?tvpot\.daum\.net/";
    if let Some(id) = cap(&format!(r"{host}mypot/(?:View|Top)\.(?:do|tv)\?.*?ownerid=([0-9a-zA-Z]+)"), url, "") {
        // An owner link with a playlist id is that playlist (yt-dlp's DaumUser hands it over).
        return Some(match query_param(url, "playlistid").filter(|p| p.chars().all(|c| c.is_ascii_digit()) && !p.is_empty()) {
            Some(p) => Kind::Playlist(p),
            None => Kind::User(id),
        });
    }
    if let Some(id) = cap(&format!(r"{host}mypot/(?:View\.do|Top\.tv)\?.*?playlistid=([0-9]+)"), url, "") {
        return Some(Kind::Playlist(id));
    }
    if let Some(id) = cap(&format!(r"{host}(?:clip/ClipView.(?:do|tv)|mypot/View.do)\?.*?clipid=(\d+)"), url, "") {
        return Some(Kind::Clip(id));
    }
    let v = cap(r"^https?://(?:(?:m\.)?tvpot\.daum\.net/v/|videofarm\.daum\.net/controller/player/VodPlayer\.swf\?vid=)([^?#&]+)", url, "")?;
    Some(Kind::Video(v))
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// The Kakao TV embed link of a tvpot video id (an alphanumeric id is a `<vid>@my` cliplink).
fn kakao_link(vid: &str) -> String {
    let id = url::form_urlencoded::parse(format!("x={}", vid.replace('+', "%2B")).as_bytes())
        .next()
        .map(|(_, v)| v.into_owned())
        .unwrap_or_else(|| vid.to_string());
    if id.chars().all(|c| c.is_ascii_digit()) {
        format!("{KAKAO_EMBED}{id}")
    } else {
        format!("{KAKAO_EMBED}{id}@my")
    }
}

async fn list(http: &Http, id: &str, key: &str) -> Result<Extracted> {
    let mut entries = Vec::new();
    let mut name = None;
    for page in 1..=200 {
        let api = format!("http://tvpot.daum.net/mypot/json/GetClipInfo.do?size=48&init=true&order=date&page={page}&{key}={id}");
        let r = http.get_json(&api, &[]).await.map_err(|e| match e.code {
            "NETWORK" | "NOT_FOUND" => ExtractError::unavailable(format!("Daum tvpot did not answer (the service has closed): {}", e.message)),
            _ => e,
        })?;
        for clip in r["clip_list"].as_array().into_iter().flatten() {
            if let Some(vid) = jstr(clip, &["vid"]) {
                entries.push(Entry { url: format!("http://tvpot.daum.net/v/{vid}"), id: Some(vid), title: jstr(clip, &["title"]), ..Default::default() });
            }
        }
        if name.is_none() {
            name = jstr(&r, &["playlist_bean", "name"]).or_else(|| jstr(&r, &["potInfo", "name"]));
        }
        if r["has_more"].as_bool() != Some(true) {
            break;
        }
    }
    let page = if key == "playlistid" {
        format!("http://tvpot.daum.net/mypot/View.do?playlistid={id}")
    } else {
        format!("http://tvpot.daum.net/mypot/View.do?ownerid={id}")
    };
    Ok(Extracted::Playlist(Playlist {
        id: id.to_string(),
        title: name.unwrap_or_else(|| id.to_string()),
        extractor: if key == "playlistid" { "daum.net:playlist" } else { "daum.net:user" }.into(),
        webpage_url: page,
        uploader: None,
        entries,
    }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Video(v) => Ok(Extracted::Url { url: kakao_link(&v) }),
        Kind::Clip(c) => Ok(Extracted::Url { url: format!("{KAKAO_EMBED}{c}") }),
        Kind::Playlist(p) => list(http, &p, "playlistid").await,
        Kind::User(u) => list(http, &u, "ownerid").await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn k(url: &str) -> Option<(&'static str, String)> {
        kind(url).map(|k| match k {
            Kind::Video(i) => ("video", i),
            Kind::Clip(i) => ("clip", i),
            Kind::Playlist(i) => ("playlist", i),
            Kind::User(i) => ("user", i),
        })
    }

    #[test]
    fn kinds() {
        assert_eq!(k("http://tvpot.daum.net/v/vab4dyeDBysyBssyukBUjBz"), Some(("video", "vab4dyeDBysyBssyukBUjBz".into())));
        assert_eq!(k("http://m.tvpot.daum.net/v/65139429"), Some(("video", "65139429".into())));
        assert_eq!(k("http://videofarm.daum.net/controller/player/VodPlayer.swf?vid=vwIpVpCQsT8%24&ref="), Some(("video", "vwIpVpCQsT8%24".into())));
        assert_eq!(k("http://tvpot.daum.net/clip/ClipView.do?clipid=52554690"), Some(("clip", "52554690".into())));
        assert_eq!(k("http://m.tvpot.daum.net/clip/ClipView.tv?clipid=54999425"), Some(("clip", "54999425".into())));
        assert_eq!(k("http://tvpot.daum.net/mypot/View.do?playlistid=6213966&clipid=73806844"), Some(("playlist", "6213966".into())));
        assert_eq!(k("http://tvpot.daum.net/mypot/View.do?ownerid=o2scDLIVbHc0"), Some(("user", "o2scDLIVbHc0".into())));
        assert_eq!(k("http://tvpot.daum.net/mypot/Top.do?ownerid=o2scDLIVbHc0"), Some(("user", "o2scDLIVbHc0".into())));
        assert_eq!(k("http://tvpot.daum.net/mypot/View.do?ownerid=o2scDLIVbHc0&playlistid=6196631"), Some(("playlist", "6196631".into())));
        assert_eq!(k("http://m.tvpot.daum.net/mypot/Top.tv?ownerid=45x1okb1If50&playlistid=3569733"), Some(("playlist", "3569733".into())));
        assert!(k("https://www.daum.net/").is_none());
    }

    #[test]
    fn kakao_links() {
        assert_eq!(kakao_link("65139429"), "https://tv.kakao.com/embed/player/cliplink/65139429");
        assert_eq!(kakao_link("07dXWRka62Y%24"), "https://tv.kakao.com/embed/player/cliplink/07dXWRka62Y$@my");
    }
}
