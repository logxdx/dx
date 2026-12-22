//! Dacast (`iframe.dacast.com/vod/<owner>/<id>`, `iframe.dacast.com/playlist/<owner>/<id>`, and the script embed
//! `player.dacast.com/js/player.js?contentId=<owner>-vod-<id>`, which `generic` turns into the iframe link):
//! the playback service's `content/access` HLS link and `content/info` metadata. DRM streams answer DRM_PROTECTED;
//! streams whose AES key link the player has to sign itself are not supported.

use crate::extract::util::{enc, host, jnum, jstr, path_parts, query_param, unsmuggle_referer};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Thumbnail};

const INFO: &str = "https://playback.dacast.com/content/info";
const ACCESS: &str = "https://playback.dacast.com/content/access";

pub fn matches(url: &str) -> bool {
    parse_ref(url).is_some()
}

/// (kind `vod`|`playlist`, owner id, content id).
fn parse_ref(url: &str) -> Option<(String, String, String)> {
    if host(url) != "iframe.dacast.com" {
        return None;
    }
    let p = path_parts(url);
    let kind = p.first().filter(|k| *k == "vod" || *k == "playlist")?;
    let ok = |s: &String| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    Some((kind.clone(), p.get(1).filter(|s| ok(s))?.clone(), p.get(2).filter(|s| ok(s))?.clone()))
}

/// `<owner>-vod-<id>` (a script embed's `contentId`) as the iframe link.
pub fn link_from_content_id(content_id: &str) -> Option<String> {
    for kind in ["vod", "playlist"] {
        if let Some((owner, id)) = content_id.split_once(&format!("-{kind}-")) {
            return Some(format!("https://iframe.dacast.com/{kind}/{owner}/{id}"));
        }
    }
    None
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (url, _) = unsmuggle_referer(url);
    let (kind, owner, id) = parse_ref(&url).ok_or_else(|| ExtractError::unsupported(&url))?;
    let mut query = format!("contentId={}&provider=universe", enc(&format!("{owner}-{kind}-{id}")));
    if let Some(t) = query_param(&url, "uss_token") {
        query += &format!("&signedKey={}", enc(&t));
    }
    let info = http.get_json(&format!("{INFO}?{query}"), &[]).await.ok();
    let ci = info.as_ref().map(|i| &i["contentInfo"]);
    if kind == "playlist" {
        let ci = ci.ok_or_else(|| ExtractError::unavailable("Dacast: no such playlist"))?;
        let entries = ci["features"]["playlist"]["contents"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| {
                Some(Entry { url: link_from_content_id(&jstr(v, &["id"])?)?, title: jstr(v, &["title"]), ..Default::default() })
            })
            .collect();
        return Ok(Extracted::Playlist(Playlist {
            id: id.clone(),
            title: ci.get("title").and_then(|t| t.as_str()).map(str::to_string).unwrap_or(id),
            extractor: "dacast:playlist".into(),
            webpage_url: url.clone(),
            uploader: None,
            entries,
        }));
    }
    let (status, access) = http.get_json_status(&format!("{ACCESS}?{query}"), &[]).await?;
    if let Some(err) = jstr(&access, &["error"]) {
        return Err(match err.as_str() {
            "Broadcaster has been blocked" | "Content is offline" => ExtractError::unavailable(format!("Dacast: {err}")),
            e if e.to_ascii_lowercase().contains("geo") => ExtractError::new("GEO_BLOCKED", format!("Dacast: {err}")),
            e if status == 403 && e.to_ascii_lowercase().contains("token") => ExtractError::login(format!("Dacast: {err}")),
            _ => ExtractError::unavailable(format!("Dacast says: {err}")),
        });
    }
    let hls = jstr(&access, &["hls"]).ok_or_else(|| ExtractError::unavailable("Dacast: no stream for this video"))?;
    if hls.contains("DRM_EXT") {
        return Err(ExtractError::drm("Dacast"));
    }
    if hls.contains("/uspaes/") {
        return Err(ExtractError::new(
            "UNSUPPORTED_URL",
            "Dacast: this stream's AES key link is signed by the player at play time, which dx's HLS downloader can't substitute",
        ));
    }
    let ci = ci.cloned().unwrap_or_default();
    let thumb = jstr(&ci, &["thumbnailUrl"]).filter(|t| t.starts_with("http"));
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(&ci, &["title"]).filter(|t| !t.is_empty()).unwrap_or_else(|| id.clone()),
        extractor: "dacast:vod".into(),
        webpage_url: format!("https://iframe.dacast.com/vod/{owner}/{id}"),
        uploader_id: Some(owner),
        description: jstr(&ci, &["description"]).filter(|t| !t.is_empty()),
        duration: jnum(&ci, &["duration"]),
        thumbnail: thumb.clone(),
        thumbnails: thumb.map(|url| vec![Thumbnail { url, width: None, height: None }]).unwrap_or_default(),
        formats: vec![Format::hls("hls", &hls)],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refs() {
        let (k, o, i) = parse_ref("https://iframe.dacast.com/vod/acae82153ef4d7a7344ae4eaa86af534/1c6143e3-5a06-371d-8695-19b96ea49090").unwrap();
        assert_eq!((k.as_str(), o.as_str(), i.as_str()), ("vod", "acae82153ef4d7a7344ae4eaa86af534", "1c6143e3-5a06-371d-8695-19b96ea49090"));
        assert!(matches("https://iframe.dacast.com/playlist/943bb1ab3c03695ba85330d92d6d226e/b632eb053cac17a9c9a02bcfc827f2d8"));
        assert!(!matches("https://www.dacast.com/support/"));
        assert_eq!(
            link_from_content_id("f9823fc6-faba-b98f-0d00-4a7b50a58c5b-vod-348c5c84-b6af-4859-bb9d-1d01009c795b").as_deref(),
            Some("https://iframe.dacast.com/vod/f9823fc6-faba-b98f-0d00-4a7b50a58c5b/348c5c84-b6af-4859-bb9d-1d01009c795b")
        );
    }
}
