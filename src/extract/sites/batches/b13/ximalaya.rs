//! Ximalaya FM (喜马拉雅FM): tracks (`ximalaya.com/[<uid>/]sound/<n>`, the 24k and 64k M4A files of the mobile track
//! API; a paid track gives the pay API's file, whose name and signature the web player decodes in the open, or a
//! preview of it without a VIP account) and albums (`ximalaya.com/[<uid>/]album/<n>`, the paged track list).

use super::common::{cap, rc4};
use crate::extract::util::{abs_url, base64_decode, enc, jnum, jstr, ju64};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Thumbnail};
use serde_json::Value;

/// The audio CDN refuses dx's default browser user agent (that exact string) with 403; it takes dx's own name.
const FILE_UA: &str = concat!("dx/", env!("CARGO_PKG_VERSION"));

fn track_id(url: &str) -> Option<String> {
    cap(r"^https?://(?:www\.|m\.)?ximalaya\.com/(?:\d+/)?sound/([0-9]+)", url, "")
}

fn album_id(url: &str) -> Option<String> {
    cap(r"^https?://(?:www\.|m\.)?ximalaya\.com/(?:\d+/)?album/([0-9]+)", url, "")
}

pub fn matches(url: &str) -> bool {
    track_id(url).is_some() || album_id(url).is_some()
}

/// The file path the pay API hides in `fileId` (indexes into an alphabet shuffled by `seed`).
fn decrypt_filename(file_id: &str, mut seed: f64) -> String {
    let mut key: Vec<char> = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ/\\:._-1234567890".chars().collect();
    let n = key.len();
    let mut cg = Vec::with_capacity(n);
    for _ in 0..n {
        seed = ((211.0 * seed + 30031.0) as i64 % 65536) as f64;
        let r = (seed / 65536.0 * key.len() as f64) as usize;
        let c = key[r];
        cg.push(c);
        key.retain(|&k| k != c);
    }
    let name: String = file_id.split('*').filter(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit())).filter_map(|p| cg.get(p.parse::<usize>().ok()?).copied()).collect();
    if name.starts_with('/') {
        name
    } else {
        format!("/{name}")
    }
}

/// The sign, token and timestamp the pay API packs into `ep` (RC4 under the web player's key).
fn decrypt_params(ep: &str) -> Option<(String, String, String)> {
    let plain = rc4(&base64_decode(ep)?, b"xkt3a41psizxrh9l");
    let p: Vec<&str> = plain.split('-').collect();
    Some((p.get(1)?.to_string(), p.get(2)?.to_string(), p.get(3)?.to_string()))
}

fn num(v: &Value, k: &str) -> Option<String> {
    match &v[k] {
        Value::Number(n) => Some(n.to_string()),
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        _ => None,
    }
}

async fn vip_format(http: &Http, scheme: &str, id: &str) -> Option<Format> {
    let ts = super::common::now_secs();
    let api = format!("{scheme}://mpay.ximalaya.com/mobile/track/pay/{id}/{ts}?device=pc&isBackend=true&_={ts}");
    let v = http.get_json(&api, &[]).await.ok()?;
    let filename = decrypt_filename(&jstr(&v, &["fileId"])?, jnum(&v, &["seed"])?);
    let (sign, token, timestamp) = decrypt_params(&jstr(&v, &["ep"])?)?;
    let link = format!(
        "{}/download/{}{}?sign={}&token={}&timestamp={}&buy_key={}&duration={}",
        jstr(&v, &["domain"])?,
        num(&v, "apiVersion")?,
        filename,
        enc(&sign),
        enc(&token),
        enc(&timestamp),
        enc(&num(&v, "buyKey").unwrap_or_default()),
        enc(&num(&v, "duration").unwrap_or_default()),
    );
    let mut f = Format::http("vip", &link, "m4a").header("User-Agent", FILE_UA);
    f.vcodec = Some("none".into());
    let (size, dur) = if link.contains("_preview_") {
        f.format_note = Some("Sample".into());
        f.preference = Some(-10);
        (ju64(&v, &["sampleLength"]), jnum(&v, &["sampleDuration"]))
    } else {
        (ju64(&v, &["totalLength"]), jnum(&v, &["duration"]))
    };
    f.filesize = size;
    if let (Some(s), Some(d)) = (size, dur.filter(|d| *d > 0.0)) {
        f.abr = Some(s as f64 * 8.0 / d / 1024.0);
    }
    Some(f)
}

async fn track(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let scheme = if url.starts_with("https") { "https" } else { "http" };
    let info = http.get_json(&format!("{scheme}://m.ximalaya.com/tracks/{id}.json"), &[]).await?;
    let title = jstr(&info, &["title"]).ok_or_else(|| ExtractError::unavailable(format!("Ximalaya: track {id} not found")))?;
    let mut formats = Vec::new();
    if info["is_paid"].as_bool() == Some(true) {
        if let Some(f) = vip_format(http, scheme, id).await {
            formats.push(f);
        }
    }
    for (bps, k) in [(24.0, "play_path_32"), (64.0, "play_path_64")] {
        if let Some(u) = jstr(&info, &[k]).filter(|u| !u.is_empty()) {
            let mut f = Format::http(&format!("{bps}k"), &abs_url(&u), "m4a").header("User-Agent", FILE_UA);
            f.abr = Some(bps);
            f.vcodec = Some("none".into());
            formats.push(f);
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::login("Ximalaya: this track is for VIP members only (pass --cookies from a signed-in session)"));
    }
    let mut thumbs: Vec<Thumbnail> = info
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(k, v)| k.starts_with("cover_url") && v.as_str().is_some_and(|s| !s.is_empty()))
        .map(|(k, v)| {
            let sq = (k == "cover_url_142").then_some(180);
            Thumbnail { url: abs_url(v.as_str().unwrap_or_default()), width: sq, height: sq }
        })
        .collect();
    thumbs.sort_by_key(|t| t.width.unwrap_or(0));
    let uid = num(&info, "uid");
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title,
        extractor: "ximalaya".into(),
        webpage_url: format!("https://www.ximalaya.com/sound/{id}"),
        uploader: jstr(&info, &["nickname"]),
        uploader_id: uid,
        description: jstr(&info, &["intro"]).map(|d| d.replace("\r\n\r\n\r\n ", "\n").replace("\r\n", "\n")),
        duration: jnum(&info, &["duration"]),
        view_count: ju64(&info, &["play_count"]),
        like_count: ju64(&info, &["favorites_count"]),
        tags: jstr(&info, &["category_name"]).into_iter().collect(),
        thumbnail: thumbs.first().map(|t| t.url.clone()),
        thumbnails: thumbs,
        formats,
        ..Default::default()
    }))
}

async fn album(http: &Http, id: &str) -> Result<Extracted> {
    let page = |n: u32| format!("https://www.ximalaya.com/revision/album/v1/getTracksList?albumId={id}&pageNum={n}");
    let first = http.get_json(&page(1), &[]).await?;
    let d = &first["data"];
    let total = ju64(d, &["trackTotalCount"]).unwrap_or(0);
    let size = ju64(d, &["pageSize"]).filter(|s| *s > 0).unwrap_or(30);
    if total == 0 && d["riskLevel"].is_number() {
        // The album API's risk control refused this client.
        return Err(ExtractError::blocked("ximalaya.com"));
    }
    let mut entries = Vec::new();
    let mut title = None;
    let mut push = |d: &Value| {
        for t in d["tracks"].as_array().into_iter().flatten() {
            let Some(tid) = num(t, "trackId") else { continue };
            if title.is_none() {
                title = jstr(t, &["albumTitle"]);
            }
            let link = jstr(t, &["url"]).map(|u| format!("https://www.ximalaya.com{u}")).unwrap_or_else(|| format!("https://www.ximalaya.com/sound/{tid}"));
            entries.push(Entry { url: link, id: Some(tid), title: jstr(t, &["title"]), duration: jnum(t, &["duration"]), uploader: None });
        }
    };
    push(d);
    let pages = total.div_ceil(size).min(1000) as u32;
    for n in 2..=pages {
        match http.get_json(&page(n), &[]).await {
            Ok(r) if r["data"]["tracks"].is_array() => push(&r["data"]),
            // Past page 1 the list needs a signed-in session (`--cookies`); without one, page 1 is the list.
            _ => break,
        }
    }
    Ok(Extracted::Playlist(Playlist {
        id: id.to_string(),
        title: title.unwrap_or_else(|| id.to_string()),
        extractor: "ximalaya:album".into(),
        webpage_url: format!("https://www.ximalaya.com/album/{id}"),
        uploader: None,
        entries,
    }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(id) = track_id(url) {
        return track(http, url, &id).await;
    }
    let id = album_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    album(http, &id).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(track_id("http://www.ximalaya.com/sound/47740352/").as_deref(), Some("47740352"));
        assert_eq!(track_id("http://m.ximalaya.com/61425525/sound/47740352/").as_deref(), Some("47740352"));
        assert_eq!(album_id("http://www.ximalaya.com/61425525/album/5534601/").as_deref(), Some("5534601"));
        assert_eq!(album_id("https://www.ximalaya.com/album/6912905").as_deref(), Some("6912905"));
        assert!(!matches("https://www.ximalaya.com/zhubo/61425525/"));
    }

    #[test]
    fn vip_decoding() {
        // Same answer as yt-dlp's `_decrypt_filename('12*3*0*45*67*', 1234)`.
        assert_eq!(decrypt_filename("12*3*0*45*67*", 1234.0), "/3yD8J");
        // `ep` is base64 of RC4("x-sign-token-ts") under the player's key.
        let plain = b"x-SIGN-TOKEN-123";
        let enc: Vec<u8> = rc4(plain, b"xkt3a41psizxrh9l").chars().map(|c| c as u8).collect();
        let ep = super::super::common::base64_encode(&enc, false);
        assert_eq!(decrypt_params(&ep), Some(("SIGN".into(), "TOKEN".into(), "123".into())));
    }
}
