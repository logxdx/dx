//! Boosty posts (`boosty.to/<blog>/posts/<uuid>`), as yt-dlp's Boosty extractor: the blog API gives the post's
//! videos (its own `ok_video` player links, or YouTube embeds). A post with several videos is a list whose items
//! are `<post>#dx-item=<video id>`. Paid posts answer `LOGIN_REQUIRED` unless `--cookies` carry the site's `auth`
//! cookie of a subscribed account (its access token is sent as the API's bearer token).

use super::common::media;
use crate::extract::util::{date_from_unix, host, jnum, jstr, ju64, path_parts};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;

const MP4_TYPES: [&str; 8] = ["tiny", "lowest", "low", "medium", "high", "full_hd", "quad_hd", "ultra_hd"];

fn post(url: &str) -> Option<(String, String)> {
    if host(url) != "boosty.to" {
        return None;
    }
    match path_parts(url).as_slice() {
        [user, p, id] if p == "posts" => Some((user.clone(), id.clone())),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    post(url).is_some()
}

fn item_fragment(url: &str) -> Option<String> {
    url.split_once("#dx-item=").map(|(_, id)| id.to_string())
}

fn formats(player_urls: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    for p in player_urls.as_array().into_iter().flatten() {
        let Some(u) = jstr(p, &["url"]).filter(|u| u.starts_with("http")) else { continue };
        let t = jstr(p, &["type"]).unwrap_or_default();
        match t.as_str() {
            "hls" | "hls_live" | "live_ondemand_hls" | "live_playback_hls" => out.push(Format::hls("hls", &u)),
            "dash" | "dash_live" | "live_playback_dash" => out.push(Format::dash("dash", &u)),
            _ => {
                if let Some(q) = MP4_TYPES.iter().position(|x| *x == t) {
                    let mut f = Format::http(&t, &u, "mp4");
                    f.preference = Some(q as i32 - 10);
                    f.height = match t.as_str() {
                        "tiny" => Some(144),
                        "lowest" => Some(240),
                        "low" => Some(360),
                        "medium" => Some(480),
                        "high" => Some(720),
                        "full_hd" => Some(1080),
                        "quad_hd" => Some(1440),
                        "ultra_hd" => Some(2160),
                        _ => None,
                    };
                    out.push(f);
                }
            }
        }
    }
    out
}

/// The `auth` cookie's access token (the cookie holds URL-encoded JSON).
fn access_token(http: &Http) -> Option<String> {
    let cookies = http.cookie_header("https://boosty.to/")?;
    let raw = cookies.split("; ").find_map(|c| c.strip_prefix("auth="))?;
    let json = url::form_urlencoded::parse(format!("x={raw}").as_bytes()).next()?.1.into_owned();
    let v: Value = serde_json::from_str(&json).ok()?;
    jstr(&v, &["accessToken"])
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (user, id) = post(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let token = access_token(http).map(|t| format!("Bearer {t}"));
    let mut headers = vec![("Accept", "application/json")];
    if let Some(t) = &token {
        headers.push(("Authorization", t.as_str()));
    }
    let api = format!("https://api.boosty.to/v1/blog/{user}/post/{id}");
    let (status, p) = http.get_json_status(&api, &headers).await?;
    if status == 404 || jstr(&p, &["error"]).as_deref() == Some("not_found") {
        return Err(ExtractError::unavailable("Boosty: no such post"));
    }
    if status == 401 || status == 403 {
        return Err(ExtractError::login("Boosty: this post requires a subscription (pass --cookies from a subscribed account)"));
    }
    let title = jstr(&p, &["title"]).unwrap_or_else(|| id.clone());
    let page = format!("https://boosty.to/{user}/posts/{id}");
    let ts = jnum(&p, &["createdAt"]).map(|t| t as i64);
    let tags: Vec<String> = p["tags"].as_array().into_iter().flatten().filter_map(|t| jstr(t, &["title"])).collect();
    let base = |vid: &str, t: &str| -> Media {
        let mut m = media("boosty", vid, t, &page);
        m.channel = jstr(&p, &["user", "name"]);
        m.channel_id = jstr(&p, &["user", "id"]);
        m.uploader = m.channel.clone();
        m.uploader_id = Some(user.clone());
        m.timestamp = ts;
        m.upload_date = ts.map(date_from_unix);
        m.tags = tags.clone();
        m.like_count = ju64(&p, &["count", "likes"]);
        m
    };
    // (entry, media when Boosty hosts the video itself)
    let mut items: Vec<(Entry, Option<Media>)> = Vec::new();
    for it in p["data"].as_array().into_iter().flatten() {
        match jstr(it, &["type"]).as_deref() {
            Some("video") => {
                if let Some(u) = jstr(it, &["url"]).filter(|u| u.starts_with("http")) {
                    items.push((Entry { url: u, ..Default::default() }, None));
                }
            }
            Some("ok_video") => {
                let vid = jstr(it, &["id"]).unwrap_or_else(|| id.clone());
                let vt = jstr(it, &["title"]).unwrap_or_else(|| title.clone());
                let mut m = base(&vid, &vt);
                m.formats = formats(&it["playerUrls"]);
                m.duration = jnum(it, &["duration"]);
                m.view_count = ju64(it, &["viewsCounter"]);
                m.thumbnail = jstr(it, &["preview"]).or_else(|| jstr(it, &["defaultPreview"]));
                let e = Entry { url: format!("{page}#dx-item={vid}"), id: Some(vid), title: Some(vt), duration: m.duration, uploader: m.uploader.clone() };
                items.push((e, Some(m)));
            }
            _ => {}
        }
    }
    // Items without any playable link (a paid post shows its videos' shells).
    items.retain(|(_, m)| m.as_ref().is_none_or(|m| !m.formats.is_empty()));
    if items.is_empty() {
        if p["hasAccess"].as_bool() == Some(false) {
            return Err(ExtractError::login("Boosty: this post requires a subscription (pass --cookies from a subscribed account)"));
        }
        return Err(ExtractError::unavailable("Boosty: no videos in this post"));
    }
    if let Some(want) = item_fragment(url) {
        return match items.into_iter().find(|(e, _)| e.id.as_deref() == Some(&want)) {
            Some((_, Some(m))) => Ok(Extracted::Video(m)),
            _ => Err(ExtractError::unavailable(format!("Boosty: no video {want} in this post"))),
        };
    }
    if items.len() == 1 {
        let (e, m) = items.pop().expect("one item");
        return Ok(match m {
            Some(m) => Extracted::Video(m),
            None => Extracted::Url { url: e.url },
        });
    }
    Ok(Extracted::Playlist(Playlist {
        id: id.clone(),
        title,
        extractor: "boosty".into(),
        webpage_url: page,
        uploader: jstr(&p, &["user", "name"]),
        entries: items.into_iter().map(|(e, _)| e).collect(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(
            post("https://boosty.to/kuplinov/posts/e55d050c-e3bb-4873-a7db-ac7a49b40c38"),
            Some(("kuplinov".into(), "e55d050c-e3bb-4873-a7db-ac7a49b40c38".into()))
        );
        assert!(post("https://boosty.to/kuplinov").is_none());
        assert_eq!(item_fragment("https://boosty.to/a/posts/b#dx-item=c").as_deref(), Some("c"));
    }

    #[test]
    fn player_urls() {
        let p = serde_json::json!([{"type": "dash_uni", "url": ""}, {"type": "hls", "url": "https://v/x.m3u8"},
            {"type": "medium", "url": "https://v/m.mp4"}, {"type": "tiny", "url": "https://v/t.mp4"}, {"type": "quad_hd", "url": ""}]);
        let f = formats(&p);
        assert_eq!(f.len(), 3);
        assert_eq!(f[1].height, Some(480));
        assert!(f[1].preference > f[2].preference);
    }
}
