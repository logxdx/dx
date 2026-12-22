//! iCloud shared albums with a public website (`www.icloud.com/sharedalbum/#<token>`): the shared-streams service's
//! `webstream` lists the album, `webasseturls` gives short-lived links to each item's files. An album is a playlist of
//! its videos (photos are left out); `.../sharedalbum/#<token>;<item guid>` is one video of it, in its best
//! derivative (Apple keeps 720p/360p versions, and the original for some uploads).

use crate::extract::util::{host, jnum, jstr};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Thumbnail};
use serde_json::{json, Value};

pub fn matches(url: &str) -> bool {
    parse_ref(url).is_some()
}

/// (album token, item guid).
fn parse_ref(url: &str) -> Option<(String, Option<String>)> {
    if host(url) != "icloud.com" {
        return None;
    }
    let (path, frag) = url.split_once('#')?;
    if !path.trim_end_matches('/').ends_with("/sharedalbum") {
        return None;
    }
    let (token, guid) = match frag.split_once(';') {
        Some((t, g)) => (t, Some(g.to_string()).filter(|g| !g.is_empty())),
        None => (frag, None),
    };
    (token.len() >= 10 && token.chars().all(|c| c.is_ascii_alphanumeric())).then(|| (token.to_string(), guid))
}

fn b62(c: char) -> u32 {
    match c {
        '0'..='9' => c as u32 - '0' as u32,
        'A'..='Z' => c as u32 - 'A' as u32 + 10,
        _ => c as u32 - 'a' as u32 + 36,
    }
}

/// The shared-streams server a token lives on, as the iCloud web client works it out.
fn partition_host(token: &str) -> String {
    let c: Vec<char> = token.chars().collect();
    let n = if c[0] == 'A' { b62(c[1]) } else { b62(c[1]) * 62 + b62(c[2]) };
    format!("p{n:02}-sharedstreams.icloud.com")
}

async fn post(http: &Http, host: &str, token: &str, call: &str, body: &Value) -> Result<(u16, Value)> {
    let url = format!("https://{host}/{token}/sharedstreams/{call}");
    let r = http
        .client()
        .post(&url)
        .header("User-Agent", &http.user_agent)
        .header("Content-Type", "text/plain")
        .header("Origin", "https://www.icloud.com")
        .header("Referer", "https://www.icloud.com/")
        .body(body.to_string())
        .send()
        .await
        .map_err(|e| ExtractError::new("NETWORK", format!("{url}: {e}")))?;
    let status = r.status().as_u16();
    let text = r.text().await.map_err(|e| ExtractError::new("NETWORK", e.to_string()))?;
    Ok((status, serde_json::from_str(&text).unwrap_or(Value::Null)))
}

/// The album, and the server that answered for it.
async fn webstream(http: &Http, token: &str) -> Result<(String, Value)> {
    let mut host = partition_host(token);
    for _ in 0..2 {
        let (status, v) = post(http, &host, token, "webstream", &json!({"streamCtag": null})).await?;
        match status {
            200 => return Ok((host, v)),
            330 => host = jstr(&v, &["X-Apple-MMe-Host"]).ok_or_else(|| ExtractError::parse("iCloud: redirect without a host"))?,
            404 => return Err(ExtractError::unavailable("iCloud: no such shared album (or its public website was turned off)")),
            s => return Err(ExtractError::new("HTTP_STATUS", format!("iCloud shared streams answered {s}"))),
        }
    }
    Err(ExtractError::parse("iCloud: too many redirects"))
}

/// The video's derivatives, best first: (name, checksum, width, height, size).
fn derivatives(photo: &Value) -> Vec<(String, String, Option<u32>, Option<u32>, Option<u64>)> {
    let mut out: Vec<_> = photo["derivatives"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(k, _)| !k.to_ascii_lowercase().contains("poster"))
        .filter_map(|(k, d)| {
            let num = |key: &str| jnum(d, &[key]).or_else(|| jstr(d, &[key]).and_then(|s| s.parse().ok()));
            Some((k.clone(), jstr(d, &["checksum"])?, num("width").map(|x| x as u32), num("height").map(|x| x as u32), num("fileSize").map(|x| x as u64)))
        })
        .collect();
    out.sort_by_key(|d| std::cmp::Reverse(d.3.unwrap_or(0) as u64 * 100_000 + d.4.unwrap_or(0) / 1_000_000));
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (url, _) = crate::extract::util::unsmuggle_referer(url);
    let (token, guid) = parse_ref(&url).ok_or_else(|| ExtractError::unsupported(&url))?;
    let (host, album) = webstream(http, &token).await?;
    let title = jstr(&album, &["streamName"]).unwrap_or_else(|| token.clone());
    let videos: Vec<&Value> = album["photos"].as_array().into_iter().flatten().filter(|p| jstr(p, &["mediaAssetType"]).as_deref() == Some("video")).collect();
    let pick = match &guid {
        Some(g) => Some(*videos.iter().find(|p| jstr(p, &["photoGuid"]).as_deref() == Some(g)).ok_or_else(|| ExtractError::unavailable("iCloud: that item is not a video of this album (or was removed)"))?),
        None if videos.len() == 1 => Some(videos[0]),
        None => None,
    };
    let Some(photo) = pick else {
        if videos.is_empty() {
            return Err(ExtractError::unsupported(&url));
        }
        return Ok(Extracted::Playlist(Playlist {
            id: token.clone(),
            title,
            extractor: "icloud:sharedalbum".into(),
            webpage_url: format!("https://www.icloud.com/sharedalbum/#{token}"),
            uploader: jstr(&album, &["userFirstName"]).map(|f| format!("{f} {}", jstr(&album, &["userLastName"]).unwrap_or_default()).trim().to_string()),
            entries: videos
                .iter()
                .filter_map(|p| {
                    let g = jstr(p, &["photoGuid"])?;
                    Some(Entry {
                        url: format!("https://www.icloud.com/sharedalbum/#{token};{g}"),
                        id: Some(g),
                        title: jstr(p, &["caption"]).filter(|c| !c.is_empty()),
                        duration: jnum(p, &["videoDuration"]).or_else(|| jstr(p, &["videoDuration"]).and_then(|s| s.parse().ok())),
                        uploader: None,
                    })
                })
                .collect(),
        }));
    };
    let g = jstr(photo, &["photoGuid"]).unwrap_or_default();
    let (status, assets) = post(http, &host, &token, "webasseturls", &json!({"photoGuids": [g]})).await?;
    if status != 200 {
        return Err(ExtractError::new("HTTP_STATUS", format!("iCloud asset links answered {status}")));
    }
    let link = |checksum: &str| -> Option<String> {
        let it = &assets["items"][checksum];
        Some(format!("https://{}{}", jstr(it, &["url_location"])?, jstr(it, &["url_path"])?))
    };
    let mut formats = Vec::new();
    for (i, (name, ck, w, h, size)) in derivatives(photo).into_iter().enumerate() {
        let Some(u) = link(&ck) else { continue };
        let ext = crate::extract::util::url_ext(&u).filter(|e| e == "mov" || e == "mp4" || e == "m4v").unwrap_or_else(|| "mp4".into());
        let mut f = Format::http(&name, &u, if ext == "m4v" { "mp4" } else { &ext });
        (f.width, f.height, f.filesize) = (w, h, size);
        f.preference = Some(-(i as i32));
        formats.push(f);
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("iCloud gave no file for this video"));
    }
    let thumb = photo["derivatives"].as_object().and_then(|m| m.iter().find(|(k, _)| k.to_ascii_lowercase().contains("poster"))).and_then(|(_, d)| jstr(d, &["checksum"])).and_then(|c| link(&c));
    let ts = jstr(photo, &["dateCreated"]).and_then(|d| crate::extract::util::unix_from_iso(&d));
    Ok(Extracted::Video(Media {
        id: g.clone(),
        title: jstr(photo, &["caption"]).filter(|c| !c.is_empty()).unwrap_or_else(|| format!("{title} - {g}")),
        extractor: "icloud:sharedalbum".into(),
        webpage_url: format!("https://www.icloud.com/sharedalbum/#{token};{g}"),
        uploader: jstr(photo, &["contributorFullName"]),
        duration: jnum(photo, &["videoDuration"]).or_else(|| jstr(photo, &["videoDuration"]).and_then(|s| s.parse().ok())),
        timestamp: ts,
        upload_date: ts.map(crate::extract::util::date_from_unix),
        thumbnail: thumb.clone(),
        thumbnails: thumb.map(|url| vec![Thumbnail { url, width: None, height: None }]).unwrap_or_default(),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refs_hosts_and_derivatives() {
        assert_eq!(parse_ref("https://www.icloud.com/sharedalbum/#B0I5yeZFhJrCTQL"), Some(("B0I5yeZFhJrCTQL".into(), None)));
        assert_eq!(parse_ref("https://www.icloud.com/sharedalbum/#B0I5yeZFhJrCTQL;ABC-1"), Some(("B0I5yeZFhJrCTQL".into(), Some("ABC-1".into()))));
        assert_eq!(parse_ref("https://www.icloud.com/photos/"), None);
        assert_eq!(partition_host("B0I5yeZFhJrCTQL"), "p18-sharedstreams.icloud.com");
        assert_eq!(partition_host("A5abcdefghij"), "p05-sharedstreams.icloud.com");
        let p = json!({"derivatives":{"PosterFrame":{"checksum":"p"},"360p":{"checksum":"a","width":"640","height":"360","fileSize":"100"},
            "720p":{"checksum":"b","width":"1280","height":"720","fileSize":"300"}}});
        let d = derivatives(&p);
        assert_eq!(d.iter().map(|x| x.0.as_str()).collect::<Vec<_>>(), vec!["720p", "360p"]);
        assert_eq!(d[0].3, Some(720));
    }
}
