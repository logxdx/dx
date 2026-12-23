//! NTS Radio: an episode (`nts.live/shows/<show>/episodes/<slug>`), whose audio lives on SoundCloud or Mixcloud and is
//! handed to dx's extractor for it; and the two live channels (`nts.live/1`, `nts.live/2`), each a 24-hour MP3 stream
//! titled with the show on air (from `nts.live/api/v2/live`).

use super::common::re;
use crate::extract::util::{html_unescape, json_after, jstr};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;
use std::sync::OnceLock;

#[derive(Debug, PartialEq)]
enum Page {
    Episode(String),
    Live(u8),
}

fn page(url: &str) -> Option<Page> {
    static EP: OnceLock<regex::Regex> = OnceLock::new();
    static LIVE: OnceLock<regex::Regex> = OnceLock::new();
    if let Some(c) = re(&EP, r"^https?://(?:www\.)?nts\.live/shows/[^/?#]+/episodes/([^/?#]+)").captures(url) {
        return Some(Page::Episode(c[1].to_string()));
    }
    let c = re(&LIVE, r"^https?://(?:www\.)?nts\.live/([12])/?(?:[?#]|$)").captures(url)?;
    Some(Page::Live(c[1].parse().ok()?))
}

pub fn matches(url: &str) -> bool {
    page(url).is_some()
}

/// The first audio source of the page's episode.
fn episode_audio(state: &Value) -> Option<String> {
    state["episode"]["audio_sources"].as_array()?.iter().find_map(|s| jstr(s, &["url"]).filter(|u| u.starts_with("http")))
}

fn live_media(api: &Value, channel: u8, url: &str) -> Media {
    let now = api["results"]
        .as_array()
        .and_then(|r| r.iter().find(|c| jstr(c, &["channel_name"]).as_deref() == Some(&channel.to_string())))
        .map(|c| &c["now"])
        .unwrap_or(&Value::Null);
    let show = jstr(now, &["broadcast_title"]).map(|t| html_unescape(&t));
    let stream = if channel == 1 { "https://stream-relay-geo.ntslive.net/stream" } else { "https://stream-relay-geo.ntslive.net/stream2" };
    Media {
        id: format!("nts{channel}"),
        title: match show {
            Some(s) => format!("NTS {channel}: {s}"),
            None => format!("NTS {channel}"),
        },
        extractor: "NTSLive".into(),
        webpage_url: url.to_string(),
        description: jstr(now, &["embeds", "details", "description"]),
        thumbnail: jstr(now, &["embeds", "details", "media", "picture_large"]),
        is_live: Some(true),
        formats: vec![Format::http("mp3", stream, "mp3").audio_only("mp3")],
        ..Default::default()
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match page(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Page::Live(ch) => {
            let api = http.get_json("https://www.nts.live/api/v2/live", &[]).await.unwrap_or(Value::Null);
            Ok(Extracted::Video(live_media(&api, ch, url)))
        }
        Page::Episode(_) => {
            let (_, html) = http.get_text(url, &[]).await.map_err(|e| match e.code {
                "NOT_FOUND" => ExtractError::unavailable("NTS: no such episode"),
                _ => e,
            })?;
            let state = json_after(&html, "window._REACT_STATE_ =")
                .or_else(|| json_after(&html, "window._REACT_STATE_="))
                .ok_or_else(|| ExtractError::parse("NTS: no page state"))?;
            let url = episode_audio(&state).ok_or_else(|| ExtractError::unavailable("NTS: this episode has no audio (not archived?)"))?;
            Ok(Extracted::Url { url })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(page("https://www.nts.live/shows/yu-su/episodes/yu-su-2nd-april-2024"), Some(Page::Episode("yu-su-2nd-april-2024".into())));
        assert_eq!(page("https://www.nts.live/1"), Some(Page::Live(1)));
        assert_eq!(page("https://nts.live/2/"), Some(Page::Live(2)));
        assert!(page("https://www.nts.live/3").is_none());
        assert!(page("https://www.nts.live/shows/yu-su").is_none());
    }

    #[test]
    fn data() {
        let s = serde_json::json!({"episode": {"audio_sources": [{"url": "https://soundcloud.com/user-643553014/pender-street-steppers-yu-su", "source": "soundcloud"}]}});
        assert_eq!(episode_audio(&s).as_deref(), Some("https://soundcloud.com/user-643553014/pender-street-steppers-yu-su"));
        let api = serde_json::json!({"results": [{"channel_name": "1", "now": {"broadcast_title": "AWE W/ LAUREL HALO (R)"}}, {"channel_name": "2", "now": {"broadcast_title": "NAOMI ASA"}}]});
        let m = live_media(&api, 2, "https://www.nts.live/2");
        assert_eq!(m.title, "NTS 2: NAOMI ASA");
        assert!(m.formats[0].url.ends_with("/stream2"));
    }
}
