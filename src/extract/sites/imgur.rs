//! Imgur videos and GIFs (`imgur.com/<id>`, `imgur.com/gallery/<slug-id>`, `imgur.com/a/<slug-id>`,
//! `imgur.com/t/<topic>/<id>`, `/topic/<topic>/<id>`, `/r/<subreddit>/<id>`, `i.imgur.com/<id>.gifv`) through the
//! post API the web app uses. An album or gallery of several videos is a playlist.

use crate::extract::util::{host, jnum, jstr, ju64, path_parts, unix_from_iso, date_from_unix};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;

/// The web app's public client id (yt-dlp uses the same one).
const CLIENT_ID: &str = "546c25a59c58ad7";

pub fn matches(url: &str) -> bool {
    target(url).is_some()
}

/// (API endpoint, id): `media` for a single post, `albums` for an album or gallery.
fn target(url: &str) -> Option<(&'static str, String)> {
    let h = host(url);
    if !(h == "imgur.com" || h == "i.imgur.com") {
        return None;
    }
    let p = path_parts(url);
    let id_of = |s: &str| {
        let s = s.split('.').next().unwrap_or(s);
        let id = s.rsplit('-').next().unwrap_or(s);
        // Ids are random mixed-case strings; an all-lowercase word is a site page (`/upload`, `/signin`).
        (id.len() >= 5
            && id.len() <= 8
            && id.chars().all(|c| c.is_ascii_alphanumeric())
            && id.chars().any(|c| c.is_ascii_uppercase() || c.is_ascii_digit()))
        .then(|| id.to_string())
    };
    match p.as_slice() {
        [kind, slug] if kind == "a" || kind == "gallery" => Some(("albums", id_of(slug)?)),
        // A gallery post seen from a topic or a subreddit (yt-dlp's ImgurGalleryIE).
        [kind, _, slug] if kind == "t" || kind == "topic" || kind == "r" => Some(("albums", id_of(slug)?)),
        [one] => Some(("media", id_of(one)?)),
        _ => None,
    }
}

fn formats_of(m: &Value) -> Vec<Format> {
    let Some(mut u) = jstr(m, &["url"]) else { return vec![] };
    let animated = m.pointer("/metadata/is_animated").and_then(Value::as_bool) == Some(true);
    if jstr(m, &["type"]).as_deref() != Some("video") && !u.ends_with(".mp4") {
        if !animated {
            return vec![];
        }
        // An animated GIF: Imgur keeps an MP4 of it next to the GIF (the "gifv").
        u = match jstr(m, &["id"]) {
            Some(id) => format!("https://i.imgur.com/{id}.mp4"),
            None => return vec![],
        };
    }
    let mut f = Format::http("mp4", &u, "mp4");
    f.width = ju64(m, &["width"]).map(|x| x as u32);
    f.height = ju64(m, &["height"]).map(|x| x as u32);
    // The listed size is the GIF's when the MP4 copy is used.
    f.filesize = ju64(m, &["size"]).filter(|_| jstr(m, &["url"]).as_deref() == Some(u.as_str()));
    if m.pointer("/metadata/has_sound").and_then(Value::as_bool) == Some(false) {
        f.acodec = Some("none".into());
    }
    vec![f]
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (endpoint, id) = target(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let api = |ep: &str| format!("https://api.imgur.com/post/v1/{ep}/{id}?client_id={CLIENT_ID}&include=media,account");
    let d: Value = match http.get_json(&api(endpoint), &[]).await {
        // A gallery link can be a single post.
        Err(e) if e.code == "NOT_FOUND" && endpoint == "albums" => http.get_json(&api("media"), &[]).await?,
        other => other?,
    };
    let media: Vec<&Value> = d["media"].as_array().map(|a| a.iter().collect()).unwrap_or_default();
    let videos: Vec<&Value> = media.iter().copied().filter(|m| !formats_of(m).is_empty()).collect();
    let title = jstr(&d, &["title"]).unwrap_or_else(|| id.clone());
    let ts = jstr(&d, &["created_at"]).and_then(|t| unix_from_iso(&t));
    let uploader = jstr(&d, &["account", "username"]);
    match videos.len() {
        0 => Err(ExtractError::unavailable("this Imgur post has no video")),
        1 => {
            let m = videos[0];
            // A gallery holding one video is that video (yt-dlp names it by the media's own id).
            let vid = if d["is_album"].as_bool() == Some(true) { jstr(m, &["id"]).unwrap_or_else(|| id.clone()) } else { id.clone() };
            Ok(Extracted::Video(Media {
                id: vid,
                title,
                extractor: "imgur".into(),
                webpage_url: jstr(&d, &["url"]).unwrap_or_else(|| format!("https://imgur.com/{id}")),
                uploader,
                timestamp: ts,
                upload_date: ts.map(date_from_unix),
                duration: jnum(m, &["metadata", "duration"]),
                view_count: ju64(&d, &["view_count"]),
                description: jstr(&d, &["description"]),
                formats: formats_of(m),
                ..Default::default()
            }))
        }
        _ => Ok(Extracted::Playlist(Playlist {
            id: id.clone(),
            title,
            extractor: "imgur".into(),
            webpage_url: format!("https://imgur.com/a/{id}"),
            uploader,
            entries: videos
                .iter()
                .filter_map(|m| {
                    let mid = jstr(m, &["id"])?;
                    Some(Entry {
                        url: format!("https://imgur.com/{mid}"),
                        id: Some(mid),
                        title: jstr(m, &["metadata", "title"]).or_else(|| jstr(m, &["id"])),
                        duration: jnum(m, &["metadata", "duration"]),
                        uploader: None,
                    })
                })
                .collect(),
        })),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn targets() {
        assert_eq!(super::target("https://imgur.com/A61SaA1"), Some(("media", "A61SaA1".into())));
        assert_eq!(super::target("https://i.imgur.com/A61SaA1.gifv"), Some(("media", "A61SaA1".into())));
        assert_eq!(super::target("https://imgur.com/gallery/funny-cat-XyZ12ab"), Some(("albums", "XyZ12ab".into())));
        assert_eq!(super::target("https://imgur.com/upload"), None);
        assert_eq!(super::target("http://imgur.com/topic/Aww/ll5Vk"), Some(("albums", "ll5Vk".into())));
        assert_eq!(super::target("https://imgur.com/t/unmuted/penguins-penguins-6lAn9VQ"), Some(("albums", "6lAn9VQ".into())));
        assert_eq!(super::target("http://imgur.com/r/aww/VQcQPhM"), Some(("albums", "VQcQPhM".into())));
        assert_eq!(super::target("https://imgur.com/t/unmuted"), None);
    }
}
