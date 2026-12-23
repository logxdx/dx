//! Islam Channel (`watch.islamchannel.tv/watch/<id>`, today's `.../watch/vod/<id>/<slug>`; series at
//! `.../series/<uuid>`). The watch page carries Simplestream's key, token and expiry; the show-stream API answers the
//! HLS link (directly, or through a tokenization link whose answer has `Streams.Adaptive`).

use super::common::re;
use crate::extract::util::{jstr, meta};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Thumbnail};
use serde_json::Value;
use std::sync::OnceLock;

fn video_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://watch\.islamchannel\.tv/watch/(?:vod/)?(\d+)").captures(url).map(|c| c[1].to_string())
}

fn series_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://watch\.islamchannel\.tv/series/([a-f\d-]+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some() || series_id(url).is_some()
}

fn data_attr(html: &str, name: &str) -> Option<String> {
    regex::Regex::new(&format!(r#"data-{name}="([^"]+)""#)).ok()?.captures(html).map(|c| crate::extract::util::html_unescape(&c[1]))
}

/// The HLS link of a show-stream answer, or the tokenization link to ask next.
fn stream_link(v: &Value) -> (Option<String>, Option<String>) {
    (jstr(&v["response"], &["stream"]).filter(|u| u.starts_with("http")), jstr(&v["response"], &["tokenization", "url"]))
}

fn series_entries(html: &str) -> Vec<Entry> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let mut out: Vec<Entry> = Vec::new();
    for c in re(&RE, r#"<a\s+href="((?:https://watch\.islamchannel\.tv)?/watch/(?:vod/)?(\d+)[^"]*)""#).captures_iter(html) {
        let id = c[2].to_string();
        if out.iter().any(|e| e.id.as_deref() == Some(id.as_str())) {
            continue;
        }
        out.push(Entry { url: crate::extract::util::url_join("https://watch.islamchannel.tv/", &c[1]), id: Some(id), ..Default::default() });
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(sid) = series_id(url) {
        let (_, html) = http.get_text(url, &[]).await?;
        return Ok(Extracted::Playlist(Playlist {
            id: sid.clone(),
            title: meta(&html, &["og:title"]).filter(|t| t != "Islam Channel - Series").unwrap_or(sid),
            extractor: "IslamChannelSeries".into(),
            webpage_url: url.to_string(),
            entries: series_entries(&html),
            ..Default::default()
        }));
    }
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (final_url, html) = http.get_text(url, &[]).await?;
    let (Some(token), Some(expiry), Some(key)) = (data_attr(&html, "token"), data_attr(&html, "expiry"), data_attr(&html, "key")) else {
        return Err(ExtractError::unavailable("Islam Channel: no player on this page"));
    };
    let h = [("Token", token.as_str()), ("Token-Expiry", expiry.as_str()), ("Uvid", id.as_str())];
    let show = http.get_json(&format!("https://v2-streams-elb.simplestreamcdn.com/api/show/stream/{id}?key={key}&platform=chrome"), &h).await?;
    if show["response"]["drm"].is_object() {
        return Err(ExtractError::drm("Islam Channel"));
    }
    let hls = match stream_link(&show) {
        (_, Some(tok)) => {
            let s = http.get_json(&tok, &h).await?;
            jstr(&s, &["Streams", "Adaptive"])
        }
        (Some(direct), None) => Some(direct),
        (None, None) => None,
    }
    .ok_or_else(|| ExtractError::unavailable("Islam Channel: no stream for this video"))?;
    let thumb = data_attr(&html, "poster").or_else(|| meta(&html, &["og:image", "twitter:image"]));
    let mut thumbnails = Vec::new();
    if let Some(t) = &thumb {
        thumbnails.push(Thumbnail { url: t.clone(), ..Default::default() });
        if let Some((base, _)) = t.split_once('?') {
            thumbnails.push(Thumbnail { url: base.to_string(), ..Default::default() });
        }
    }
    Ok(Extracted::Video(Media {
        title: meta(&html, &["og:title", "twitter:title"]).unwrap_or_else(|| id.clone()),
        id,
        extractor: "IslamChannel".into(),
        webpage_url: final_url,
        description: meta(&html, &["og:description", "twitter:description", "description"]),
        thumbnail: thumb,
        thumbnails,
        formats: vec![Format::hls("hls", &hls)],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links_and_answers() {
        assert_eq!(video_id("https://watch.islamchannel.tv/watch/38604310").as_deref(), Some("38604310"));
        assert_eq!(video_id("https://watch.islamchannel.tv/watch/vod/38604310/omar-young-omar").as_deref(), Some("38604310"));
        assert_eq!(series_id("https://watch.islamchannel.tv/series/a6cccef3-3ef1-11eb-bc19-06b69c2357cd").as_deref(), Some("a6cccef3-3ef1-11eb-bc19-06b69c2357cd"));
        assert_eq!(stream_link(&json!({"response": {"stream": "https://x/i.m3u8", "tokenization": null}})), (Some("https://x/i.m3u8".into()), None));
        let html = r#"<a href="https://watch.islamchannel.tv/watch/vod/39714772/omar-series-finale" class="x"><a href="/watch/38604310" data-video-type="show"><a href="/watch/vod/39714772/omar">"#;
        let e = series_entries(html);
        assert_eq!(e.len(), 2);
        assert_eq!(e[1].url, "https://watch.islamchannel.tv/watch/38604310");
    }
}
