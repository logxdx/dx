//! Google Photos shared links (`photos.app.goo.gl/<code>`, `photos.google.com/share/<album>?key=...`, and one item of
//! a shared album, `.../share/<album>/photo/<item>?key=...`). The page's `ds:1` data lists the items; an item is a
//! video when its metadata carries a duration and transcodes (key `76647426`). A video's original file comes from its
//! `lh3` link with `=dv`, the transcodes with `=m37`/`=m22`/`=m18`. An album is a playlist of its videos (photos are
//! left out); a single video link is that video.

use crate::extract::util::{host, json_at, meta, path_parts, query_param};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Thumbnail};
use serde_json::Value;

pub fn matches(url: &str) -> bool {
    let h = host(url);
    let p = path_parts(url);
    match h.as_str() {
        "photos.app.goo.gl" => p.len() == 1,
        "photos.google.com" => {
            let p: Vec<&str> = p.iter().map(String::as_str).skip_while(|s| *s == "u" || s.chars().all(|c| c.is_ascii_digit())).collect();
            p.first() == Some(&"share") && p.len() >= 2
        }
        _ => false,
    }
}

/// The `ds:1` data blob of a shared page.
fn page_data(html: &str) -> Option<Value> {
    let start = html.find("AF_initDataCallback({key: 'ds:1'")?;
    let data = html[start..].find("data:")? + start + 5;
    json_at(html, data)
}

/// A video item: (media key, lh3 link, width, height, duration in s, taken at (unix s), transcodes `(itag, w, h)`).
struct Item {
    key: String,
    base: String,
    width: Option<u32>,
    height: Option<u32>,
    duration: Option<f64>,
    taken: Option<i64>,
    itags: Vec<(u32, Option<u32>, Option<u32>)>,
}

fn video_item(it: &Value) -> Option<Item> {
    let a = it.as_array()?;
    let info = a.iter().rev().find_map(|x| x.as_object())?.get("76647426")?;
    let n = |v: &Value| v.as_u64().map(|x| x as u32);
    let itags = info
        .get(7)
        .and_then(Value::as_array)
        .map(|l| l.iter().filter_map(|t| Some((n(t.get(0)?)?, t.get(1).and_then(n), t.get(2).and_then(n)))).collect())
        .unwrap_or_default();
    Some(Item {
        key: a.first()?.as_str()?.to_string(),
        base: a.get(1)?.get(0)?.as_str()?.to_string(),
        width: info.get(2).and_then(n).or_else(|| a[1].get(1).and_then(n)),
        height: info.get(3).and_then(n).or_else(|| a[1].get(2).and_then(n)),
        duration: info.get(0).and_then(Value::as_f64).map(|ms| ms / 1000.0),
        taken: a.get(2).and_then(Value::as_i64).map(|ms| ms / 1000),
        itags,
    })
}

fn formats(item: &Item) -> Vec<Format> {
    let mut out = Vec::new();
    for (itag, w, h) in &item.itags {
        let mut f = Format::http(&itag.to_string(), &format!("{}=m{itag}", item.base), "mp4");
        f.width = *w;
        f.height = *h;
        out.push(f);
    }
    let mut f = Format::http("original", &format!("{}=dv", item.base), "mp4");
    f.width = item.width;
    f.height = item.height;
    f.preference = Some(1);
    out.push(f);
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (url, _) = crate::extract::util::unsmuggle_referer(url);
    let (page_url, html) = http.get_text(&url, &[]).await?;
    if !matches(&page_url) {
        return Err(ExtractError::unavailable("Google Photos: the link doesn't lead to a shared album or item (removed, or private)"));
    }
    let d = page_data(&html).ok_or_else(|| ExtractError::login("Google Photos: no shared items on this page (private, or the link was turned off)"))?;
    let page_title = meta(&html, &["og:title"]).filter(|t| !t.is_empty());
    let parts = path_parts(&page_url);
    let share_pos = parts.iter().position(|s| s == "share").unwrap_or(0);
    let album = parts.get(share_pos + 1).cloned().unwrap_or_default();
    let key = query_param(&page_url, "key");
    let photo = parts.get(share_pos + 2).map(String::as_str) == Some("photo");
    if photo {
        let item = video_item(&d[0]).ok_or_else(|| ExtractError::new("UNSUPPORTED_URL", "Google Photos: this item is a photo, not a video"))?;
        let thumb = format!("{}=w1280", item.base);
        // The page has no title of its own; the album it belongs to names it.
        let album_name = d[4].as_object().and_then(|o| o.values().find_map(|v| v.get(5)?.as_str().filter(|s| !s.is_empty()).map(str::to_string)));
        let when = item.taken.map(crate::extract::util::date_from_unix);
        let title = page_title.or(album_name).unwrap_or_else(|| "Google Photos video".into());
        let title = match when {
            Some(w) => format!("{title} {}-{}-{}", &w[..4], &w[4..6], &w[6..]),
            None => title,
        };
        return Ok(Extracted::Video(Media {
            id: item.key.clone(),
            title,
            extractor: "googlephotos".into(),
            webpage_url: page_url.clone(),
            duration: item.duration,
            timestamp: item.taken,
            upload_date: item.taken.map(crate::extract::util::date_from_unix),
            thumbnail: Some(thumb.clone()),
            thumbnails: vec![Thumbnail { url: thumb, width: Some(1280), height: None }],
            formats: formats(&item),
            ..Default::default()
        }));
    }
    let videos: Vec<Item> = d[1].as_array().into_iter().flatten().filter_map(video_item).collect();
    if videos.is_empty() {
        return Err(ExtractError::new("UNSUPPORTED_URL", "Google Photos: this album has no videos"));
    }
    let title = d[3].get(1).and_then(Value::as_str).filter(|t| !t.is_empty()).map(str::to_string).or(page_title).unwrap_or_else(|| album.clone());
    let link = |k: &str| match &key {
        Some(key) => format!("https://photos.google.com/share/{album}/photo/{k}?key={key}"),
        None => format!("https://photos.google.com/share/{album}/photo/{k}"),
    };
    Ok(Extracted::Playlist(Playlist {
        id: album.clone(),
        title,
        extractor: "googlephotos:album".into(),
        webpage_url: page_url.clone(),
        uploader: None,
        entries: videos.iter().map(|v| Entry { url: link(&v.key), id: Some(v.key.clone()), duration: v.duration, ..Default::default() }).collect(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links_and_items() {
        assert!(matches("https://photos.app.goo.gl/McwLoNeCqWVNnVD49"));
        assert!(matches("https://photos.google.com/share/AF1QipNi8VN2pw2Ya_xCV8eFgzEZmiXDy1?key=abc"));
        assert!(matches("https://photos.google.com/u/0/share/AF1Qip/photo/AF1QipP?key=abc"));
        assert!(!matches("https://photos.google.com/"));
        assert!(!matches("https://photos.google.com/albums"));
        let html = r#"<script>AF_initDataCallback({key: 'ds:1', hash: '2', data:[null,[["AF1QipVid",["https://lh3.googleusercontent.com/pw/v",1920,800,null],1644205142000,"x",3600000,1,["o"],[[2]],2,0,{"15":52954,"76647426":[164852,null,1920,800,null,4,134,[[37,1920,800],[18,640,266]]]}],["AF1QipPhoto",["https://lh3.googleusercontent.com/pw/p",100,100],1,"y",0,1,["o"],[[2]],2,0,{"15":1}]],"",["AF1QipAlbum","Trip"]], sideChannel: {}});</script>"#;
        let d = page_data(html).unwrap();
        let vids: Vec<Item> = d[1].as_array().unwrap().iter().filter_map(video_item).collect();
        assert_eq!(vids.len(), 1);
        let v = &vids[0];
        assert_eq!((v.key.as_str(), v.duration, v.taken), ("AF1QipVid", Some(164.852), Some(1644205142)));
        let f = formats(v);
        assert_eq!(f.len(), 3);
        assert_eq!(f[0].url, "https://lh3.googleusercontent.com/pw/v=m37");
        assert_eq!((f[2].format_id.as_str(), f[2].url.as_str(), f[2].height), ("original", "https://lh3.googleusercontent.com/pw/v=dv", Some(800)));
    }
}
