//! Mux Video (`player.mux.com/<playback-id>`, `stream.mux.com/<playback-id>.m3u8`, `stream.new/v/<playback-id>`):
//! the playback id's HLS manifest, with the playback token for signed videos (`?playback-token=` / `?token=`).
//! Pages with a `<mux-player playback-id=...>` element or a Mux iframe are sent here by `generic`, which puts the
//! element's `metadata-video-title` in the link (the Mux iframe player takes the same query parameter).

use crate::extract::util::{enc, host, path_parts, query_param, unsmuggle_referer};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};
use std::collections::BTreeMap;

pub fn matches(url: &str) -> bool {
    playback_id(url).is_some()
}

fn playback_id(url: &str) -> Option<String> {
    let h = host(url);
    let p = path_parts(url);
    let raw = match (h.as_str(), p.first().map(String::as_str)) {
        ("player.mux.com", Some(id)) => id.to_string(),
        ("stream.mux.com", Some(id)) => id.strip_suffix(".m3u8")?.to_string(),
        ("stream.new", Some("v")) => p.get(1)?.clone(),
        _ => return None,
    };
    (raw.len() >= 20 && raw.chars().all(|c| c.is_ascii_alphanumeric())).then_some(raw)
}

/// The `<mux-player>`/`<mux-video>` link the generic extractor hands over: player URL with token and title.
pub fn embed_link(playback_id: &str, token: Option<&str>, title: Option<&str>) -> String {
    let (id, inline_token) = match playback_id.split_once('?') {
        Some((id, q)) => (id, query_param(&format!("https://x/?{q}"), "token")),
        None => (playback_id, None),
    };
    let mut u = format!("https://player.mux.com/{id}");
    let mut sep = '?';
    if let Some(t) = token.map(str::to_string).or(inline_token).filter(|t| !t.is_empty()) {
        u += &format!("{sep}playback-token={}", enc(&t));
        sep = '&';
    }
    if let Some(t) = title.filter(|t| !t.trim().is_empty()) {
        u += &format!("{sep}metadata-video-title={}", enc(t.trim()));
    }
    u
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (url, embedder) = unsmuggle_referer(url);
    let id = playback_id(&url).ok_or_else(|| ExtractError::unsupported(&url))?;
    let token = query_param(&url, "playback-token").or_else(|| query_param(&url, "token"));
    let mut hls = format!("https://stream.mux.com/{id}.m3u8");
    if let Some(t) = &token {
        hls += &format!("?token={}", enc(t));
    }
    let referer = embedder.unwrap_or_else(|| "https://player.mux.com/".into());
    match http.probe(&hls, &[("Referer", &referer)]).await {
        Ok(_) => {}
        Err(e) if e.code == "HTTP_FORBIDDEN" => {
            return Err(ExtractError::login("Mux: this video needs a signed playback token from the site that embeds it"))
        }
        Err(e) if e.code == "NOT_FOUND" => return Err(ExtractError::unavailable("Mux: no such playback id")),
        Err(e) => return Err(e),
    }
    let title = query_param(&url, "metadata-video-title").or_else(|| query_param(&url, "title")).unwrap_or_else(|| id.clone());
    let thumb = format!("https://image.mux.com/{id}/thumbnail.jpg");
    let mut headers = BTreeMap::new();
    headers.insert("Referer".to_string(), referer);
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title,
        extractor: "mux".into(),
        webpage_url: format!("https://player.mux.com/{id}"),
        thumbnail: token.is_none().then(|| thumb.clone()),
        thumbnails: if token.is_none() { vec![Thumbnail { url: thumb, width: None, height: None }] } else { vec![] },
        formats: vec![Format::hls("hls", &hls)],
        http_headers: headers,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_embed_links() {
        let id = "OCtRWZiZqKvLbnZ32WSEYiGNvHdAmB01j";
        assert_eq!(playback_id(&format!("https://stream.new/v/{id}/embed")).as_deref(), Some(id));
        assert_eq!(playback_id(&format!("https://player.mux.com/{id}?autoplay=1")).as_deref(), Some(id));
        assert_eq!(playback_id(&format!("https://stream.mux.com/{id}.m3u8")).as_deref(), Some(id));
        assert_eq!(playback_id("https://www.mux.com/player"), None);
        assert_eq!(playback_id("https://player.mux.com/"), None);
        assert_eq!(embed_link(id, None, None), format!("https://player.mux.com/{id}"));
        assert_eq!(
            embed_link(&format!("{id}?token=abc"), None, Some("My talk")),
            format!("https://player.mux.com/{id}?playback-token=abc&metadata-video-title=My+talk")
        );
    }
}
