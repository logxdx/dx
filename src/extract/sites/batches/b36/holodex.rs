//! Holodex (`holodex.net/watch/<YouTube id>`, `.../watch/<id>?playlist=<n>`, `.../api/v2/playlist/<n>`), the VTuber
//! index: a watch link is the YouTube video (handed to dx's YouTube extractor); a playlist link lists the playlist's
//! YouTube videos (its API answers only with the site as Referer).

use super::common::re;
use crate::extract::util::{jstr, query_param};
use crate::extract::{Entry, ExtractError, Extracted, Http, Playlist, Result};
use std::sync::OnceLock;

fn parse_url(url: &str) -> Option<(Option<String>, Option<String>)> {
    static PL: OnceLock<regex::Regex> = OnceLock::new();
    static WATCH: OnceLock<regex::Regex> = OnceLock::new();
    if let Some(c) = re(&PL, r"^https?://(?:www\.|staging\.)?holodex\.net/api/v2/playlist/(\d+)").captures(url) {
        return Some((None, Some(c[1].to_string())));
    }
    let c = re(&WATCH, r"^https?://(?:www\.|staging\.)?holodex\.net/watch/([\w-]{11})").captures(url)?;
    let pl = query_param(url, "playlist").filter(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()));
    Some((Some(c[1].to_string()), pl))
}

pub fn matches(url: &str) -> bool {
    parse_url(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (video, playlist) = parse_url(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let Some(pl) = playlist else {
        let v = video.ok_or_else(|| ExtractError::unsupported(url))?;
        return Ok(Extracted::Url { url: format!("https://www.youtube.com/watch?v={v}") });
    };
    let data = http
        .get_json(&format!("https://holodex.net/api/v2/playlist/{pl}"), &[("Referer", "https://holodex.net/")])
        .await?;
    let entries = data["videos"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| {
            let id = jstr(v, &["id"])?;
            Some(Entry {
                url: format!("https://www.youtube.com/watch?v={id}"),
                id: Some(id),
                title: jstr(v, &["title"]),
                duration: crate::extract::util::jnum(v, &["duration"]).filter(|d| *d > 0.0),
                uploader: jstr(v, &["channel", "name"]),
            })
        })
        .collect();
    Ok(Extracted::Playlist(Playlist {
        title: jstr(&data, &["name"]).unwrap_or_else(|| pl.clone()),
        id: pl,
        extractor: "Holodex".into(),
        webpage_url: url.to_string(),
        uploader: None,
        entries,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(parse_url("https://holodex.net/watch/9kQ2GtvDV3s"), Some((Some("9kQ2GtvDV3s".into()), None)));
        assert_eq!(parse_url("https://holodex.net/api/v2/playlist/239"), Some((None, Some("239".into()))));
        assert_eq!(parse_url("https://holodex.net/watch/_m2mQyaofjI?foo=bar&playlist=69"), Some((Some("_m2mQyaofjI".into()), Some("69".into()))));
        assert!(matches("https://staging.holodex.net/watch/rJJTJA_T_b0?playlist=25"));
        assert!(!matches("https://holodex.net/channel/UCJFZiqLMntJufDCHc6bQixg"));
    }
}
