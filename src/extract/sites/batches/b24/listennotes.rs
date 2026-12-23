//! Listen Notes podcast episode pages (`listennotes.com/podcasts/<show>/<episode-slug>-<id>/`): the audio link and
//! details come from the page's `original-content` JSON and its play-button toolbar.

use super::common::{attributes, clean_html, clean_podcast_url, element_by_class, podcast_format, search};
use crate::extract::util::{host, html_unescape, json_after, jstr, meta, parse_duration, path_parts};
use crate::extract::{ExtractError, Extracted, Http, Media, Result};
use serde_json::Value;

fn episode_id(url: &str) -> Option<String> {
    if host(url) != "listennotes.com" {
        return None;
    }
    let p = path_parts(url);
    match p.as_slice() {
        [pod, _show, slug, ..] if pod == "podcasts" && slug != "embed" => {
            // Short ids are 11 characters and may hold a '-' themselves.
            let n = slug.chars().count();
            if n > 12 && slug.is_char_boundary(slug.len() - 12) && slug.as_bytes()[slug.len() - 12] == b'-' {
                return Some(slug[slug.len() - 11..].to_string());
            }
            slug.rsplit_once('-').map(|(_, id)| id.to_string()).filter(|id| !id.is_empty())
        }
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    episode_id(url).is_some() && url.split(['?', '#']).next().is_some_and(|u| u.ends_with('/') || path_parts(url).len() > 3)
}

fn parse(page: &str, id: &str, url: &str) -> Result<Media> {
    let data = page
        .find(r#"<script id="original-content""#)
        .and_then(|i| json_after(&page[i..], ">"))
        .unwrap_or(Value::Null);
    let toolbar = search(r#"(?s)(<[a-z]+[^>]+id="episode-(?:no-)?play-button-toolbar"[^>]*>)"#, page).map(|t| attributes(&t)).unwrap_or_default();
    let audio = jstr(&data, &["audio"])
        .or_else(|| toolbar.get("data-audio").cloned())
        .ok_or_else(|| ExtractError::unavailable("Listen Notes gave no audio for this episode"))?;
    let og = meta(page, &["og:description", "description", "twitter:description"]).unwrap_or_default();
    let (og_dur, og_desc) = match og.split_once(" - ") {
        Some((d, rest)) if !d.is_empty() && d.chars().all(|c| c.is_ascii_digit() || c == ':') => (Some(d.to_string()), Some(rest.trim().to_string())),
        _ => (None, None),
    };
    let h1 = search(r"(?s)<h1[^>]*>(.*?)</h1>", page).map(|h| clean_html(&h)).filter(|s| !s.is_empty());
    let title = toolbar
        .get("data-title")
        .cloned()
        .or(h1)
        .or_else(|| meta(page, &["og:title", "title", "twitter:title"]))
        .ok_or_else(|| ExtractError::parse("Listen Notes: no title"))?;
    let description = element_by_class(page, "ln-text-p")
        .map(|d| {
            let d = regex::Regex::new(r"(</?(div|p)>\s*)+").map(|r| r.replace_all(&d, "<br/><br/>").into_owned()).unwrap_or(d);
            clean_html(&d)
        })
        .filter(|d| !d.is_empty())
        .or(og_desc);
    let duration = jstr(&data, &["audio_length"])
        .or_else(|| toolbar.get("data-duration").cloned())
        .or(og_dur)
        .and_then(|d| parse_duration(&d));
    let mut f = podcast_format("", &clean_podcast_url(&audio));
    if f.ext.len() > 4 {
        f.ext = "mp3".into();
    }
    Ok(Media {
        id: id.to_string(),
        title: html_unescape(&title),
        extractor: "ListenNotes".into(),
        webpage_url: url.to_string(),
        description,
        duration,
        channel: toolbar.get("data-channel-title").cloned(),
        channel_id: jstr(&data, &["channel_short_uuid"]),
        uploader: toolbar.get("data-channel-title").cloned(),
        thumbnail: toolbar.get("data-image").cloned(),
        formats: vec![f],
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = episode_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http.get_text(url, &[]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("Listen Notes: no such episode"),
        _ => e,
    })?;
    Ok(Extracted::Video(parse(&page, &id, url)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(
            episode_id("https://www.listennotes.com/podcasts/thriving-on-overload/tim-oreilly-on-noticing-KrDgvNb_u1n/").as_deref(),
            Some("KrDgvNb_u1n")
        );
        assert_eq!(episode_id("https://www.listennotes.com/podcasts/x/some-episode-4DQTzdS5-j7/").as_deref(), Some("4DQTzdS5-j7"));
        assert!(matches("https://www.listennotes.com/podcasts/ask-noah-show/episode-177-wireguard-with-lwEA3154JzG/"));
        assert!(!matches("https://www.listennotes.com/podcasts/ask-noah-show-noah-j-chelliah-4DQTzdS5-j7/"));
        assert!(!matches("https://www.listennotes.com/"));
    }

    #[test]
    fn page() {
        let p = r#"<html><meta property="og:description" content="01:04:21 - Jason joins us" />
<script id="original-content" type="application/json">
{"uuid": "8c89", "channel_short_uuid": "4DQ", "audio": "https://aphid.fireside.fm/d/1/a.mp3", "audio_length": "01:04:21"}
</script>
<div id="episode-play-button-toolbar" data-audio="https://audio.listennotes.com/e/p/8c/" data-title="Episode 177: WireGuard"
  data-channel-title="Ask Noah Show">
<div class="ln-text-links ln-text-p"><p>Jason &amp; co</p><p>More</p></div>"#;
        let m = parse(p, "lwEA", "https://u").unwrap();
        assert_eq!(m.title, "Episode 177: WireGuard");
        assert_eq!(m.formats[0].url, "https://aphid.fireside.fm/d/1/a.mp3");
        assert_eq!(m.duration, Some(3861.0));
        assert_eq!(m.description.as_deref(), Some("Jason & co\nMore"));
        assert_eq!(m.channel.as_deref(), Some("Ask Noah Show"));
    }
}
