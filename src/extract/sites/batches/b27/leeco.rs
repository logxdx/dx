//! Le (乐视, `le.com/ptv/vplay/<id>.html`, `sports.le.com/{match,video}/<id>.html`, `lesports.com/...`): the Flash
//! player's `playJson` API (with its time key) lists each quality's dispatch link, whose node list gives the HLS
//! playlist; playlists the player encrypted (`vc_01`) are decrypted in memory, which dx's HLS engine can't take, so
//! those answer EXTRACTOR_FAILED. Le's playlists (`*.le.com/<kind>/<id>`) list their videos. China only.

use super::common::{cap, now_secs};
use crate::extract::util::{jstr, meta};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};

fn media_id(url: &str) -> Option<String> {
    cap(r"^https?://(?:www\.le\.com/ptv/vplay|(?:sports\.le|(?:www\.)?lesports)\.com/(?:match|video))/(\d+)\.html", url, "")
}

fn playlist_id(url: &str) -> Option<String> {
    if media_id(url).is_some() {
        return None;
    }
    let re = crate::extract::util::regex_cached(r"^https?://[a-z]+\.le\.com/([a-z]+)/([a-z0-9_]+)").ok()?;
    let c = re.captures(url)?;
    (!c[1].starts_with("video")).then(|| c[2].to_string())
}

pub fn matches(url: &str) -> bool {
    media_id(url).is_some() || playlist_id(url).is_some()
}

/// Rotate right by `n` bits (LetvPlayer.swf's `ror`).
fn ror(x: u32, n: u32) -> u32 {
    x.rotate_right(n % 32)
}

/// The `tkey` the player sends: the time rotated and mixed with a constant.
fn time_key(t: u32) -> u32 {
    const K: u32 = 185025305;
    ror(t, K % 17) ^ K
}

/// The player's M3U8 obfuscation (`vc_01` + nibble-rotated bytes), undone.
fn decrypt_m3u8(data: &[u8]) -> Vec<u8> {
    if data.len() < 5 || !data[..5].eq_ignore_ascii_case(b"vc_01") {
        return data.to_vec();
    }
    let d = &data[5..];
    let mut nib: Vec<u8> = d.iter().flat_map(|b| [b / 16, b % 16]).collect();
    let idx = nib.len().saturating_sub(11);
    nib.rotate_left(idx);
    (0..d.len()).map(|i| nib[2 * i] * 16 + nib[2 * i + 1]).collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(pid) = playlist_id(url) {
        return playlist(http, url, &pid).await;
    }
    let id = media_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http.get_text(url, &[]).await?;
    let api = format!(
        "http://player-pc.le.com/mms/out/video/playJson?id={id}&platid=1&splatid=105&format=1&source=1000&tkey={}&domain=www.le.com&region=cn",
        time_key(now_secs() as u32)
    );
    let pj = http.get_json(&api, &[]).await?;
    let status = &pj["msgs"]["playstatus"];
    if status["status"].as_i64() == Some(0) {
        return Err(match status["flag"].as_i64() {
            Some(1) => ExtractError::new("GEO_BLOCKED", "Le: this video is only available in China"),
            Some(f) => ExtractError::unavailable(format!("Le: generic error, flag = {f}")),
            None => ExtractError::unavailable(format!("Le: the player API refused this video (status {})", pj["msgs"]["statuscode"])),
        });
    }
    let playurl = &pj["msgs"]["playurl"];
    let domain = jstr(playurl, &["domain", "0"]).ok_or_else(|| ExtractError::parse("Le: no play domain"))?;
    let mut formats = Vec::new();
    let mut encrypted = false;
    for (fid, d) in playurl["dispatch"].as_object().into_iter().flatten() {
        let Some(path) = jstr(d, &["0"]) else { continue };
        let nodes = http.get_json(&format!("{domain}{path}&m3v=1&format=1&expect=3&tss=ios"), &[]).await?;
        let Some(loc) = jstr(&nodes, &["nodelist", "0", "location"]) else { continue };
        let r = http.client().get(&loc).header("User-Agent", &http.user_agent).send().await;
        let Ok(body) = (match r {
            Ok(r) => r.bytes().await.map(|b| b.to_vec()),
            Err(e) => Err(e),
        }) else {
            continue;
        };
        if body.len() >= 5 && body[..5].eq_ignore_ascii_case(b"vc_01") {
            // A decrypted playlist of one file can still be fetched directly.
            let plain = String::from_utf8_lossy(&decrypt_m3u8(&body)).into_owned();
            match crate::extract::hls::single_segment(&plain, &loc) {
                Some(seg) => {
                    let mut f = Format::http(&format!("http-{fid}"), &seg, "mp4");
                    f.height = fid.strip_suffix('p').and_then(|h| h.parse().ok());
                    formats.push(f);
                }
                None => encrypted = true,
            }
            continue;
        }
        let mut f = Format::hls(&format!("hls-{fid}"), &loc);
        f.height = fid.strip_suffix('p').and_then(|h| h.parse().ok());
        formats.push(f);
    }
    if formats.is_empty() {
        if encrypted {
            return Err(ExtractError::new(
                "EXTRACTOR_FAILED",
                "Le: the player's playlists are obfuscated (vc_01) and must be served from memory, which dx's HLS engine doesn't support",
            ));
        }
        return Err(ExtractError::unavailable("Le: no playable stream"));
    }
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(playurl, &["title"]).unwrap_or_else(|| id.clone()),
        extractor: "Le".into(),
        webpage_url: url.to_string(),
        thumbnail: jstr(playurl, &["pic"]),
        description: meta(&page, &["description"]),
        formats,
        ..Default::default()
    }))
}

async fn playlist(http: &Http, url: &str, pid: &str) -> Result<Extracted> {
    let (_, page) = http.get_text(url, &[]).await?;
    let re = crate::extract::util::regex_cached(r#"<a[^>]+href="http://www\.letv\.com/ptv/vplay/(\d+)\.html"#).expect("valid regex");
    let mut seen = Vec::new();
    for c in re.captures_iter(&page) {
        if !seen.contains(&c[1].to_string()) {
            seen.push(c[1].to_string());
        }
    }
    if seen.is_empty() {
        return Err(ExtractError::unavailable("Le: this playlist lists no videos"));
    }
    let title = meta(&page, &["keywords"]).and_then(|k| k.split('，').next().map(str::to_string)).unwrap_or_else(|| pid.to_string());
    Ok(Extracted::Playlist(Playlist {
        id: pid.to_string(),
        title,
        extractor: "LePlaylist".into(),
        webpage_url: url.to_string(),
        entries: seen.into_iter().map(|id| Entry { url: format!("http://www.le.com/ptv/vplay/{id}.html"), id: Some(id), ..Default::default() }).collect(),
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(media_id("http://www.le.com/ptv/vplay/22005890.html").as_deref(), Some("22005890"));
        assert_eq!(media_id("http://sports.le.com/video/25737697.html").as_deref(), Some("25737697"));
        assert_eq!(media_id("http://www.lesports.com/match/1023203003.html").as_deref(), Some("1023203003"));
        assert_eq!(playlist_id("http://www.le.com/tv/46177.html").as_deref(), Some("46177"));
        assert_eq!(playlist_id("http://tv.le.com/izt/wuzetian/index.html").as_deref(), Some("wuzetian"));
        assert_eq!(playlist_id("http://list.le.com/listn/c1009_sc532002_d2_p1_o1.html").as_deref(), Some("c1009_sc532002_d2_p1_o1"));
        assert_eq!(playlist_id("http://sports.le.com/video/25737697.html"), None);
        assert_eq!(playlist_id("http://www.le.com/ptv/vplay/22005890.html"), None);
    }

    #[test]
    fn keys() {
        // Python: ror(param1, n) with urshift, then ^ 185025305.
        let py_ror = |mut x: u32, n: u32| {
            for _ in 0..n {
                x = (x >> 1) + ((x & 1) << 31);
            }
            x
        };
        let t = 1_700_000_000u32;
        assert_eq!(time_key(t), py_ror(t, 185025305 % 17) ^ 185025305);
        let plain = b"#EXTM3U\n#EXT-X-ENDLIST\n";
        // Encrypt with the inverse rotation, then check the round trip.
        let mut nib: Vec<u8> = plain.iter().flat_map(|b| [b / 16, b % 16]).collect();
        let idx = nib.len() - 11;
        nib.rotate_right(idx);
        let enc: Vec<u8> = (0..plain.len()).map(|i| nib[2 * i] * 16 + nib[2 * i + 1]).collect();
        let mut data = b"vc_01".to_vec();
        data.extend(enc);
        assert_eq!(decrypt_m3u8(&data), plain.to_vec());
        assert_eq!(decrypt_m3u8(b"#EXTM3U"), b"#EXTM3U".to_vec());
    }
}
