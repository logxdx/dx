//! Cozy.tv replays (yt-dlp's CozyTV): `cozy.tv/<user>/replays/<date>`. The replay's details come from
//! `api.cozy.tv/cache/<user>/replay/<date>` and the video is the HLS playlist on the Foxtrot CDN.

use super::common::{rx, unified_strdate};
use crate::extract::util::{jnum, jstr};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

fn parse(url: &str) -> Option<(String, String)> {
    let c = rx(r"^https?://(?:www\.)?cozy\.tv/([^/]+)/replays/([^/$#&?]+)").captures(url)?;
    Some((c[1].to_string(), c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    parse(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (user, date) = parse(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let data = http.get_json(&format!("https://api.cozy.tv/cache/{user}/replay/{date}"), &[]).await.map_err(|e| {
        if e.code == "NETWORK" {
            ExtractError::new("NETWORK", format!("Cozy.tv: the replay API does not answer (the site has closed): {}", e.message))
        } else {
            e
        }
    })?;
    Ok(Extracted::Video(Media {
        id: format!("{user}-{date}"),
        title: jstr(&data, &["title"]).unwrap_or_else(|| format!("{user} {date}")),
        extractor: "CozyTV".into(),
        webpage_url: url.into(),
        uploader: jstr(&data, &["user"]).or(Some(user.clone())),
        upload_date: jstr(&data, &["date"]).and_then(|d| unified_strdate(&d)),
        duration: jnum(&data, &["duration"]),
        is_live: Some(false),
        formats: vec![Format::hls("hls", &format!("https://cozycdn.foxtrotstream.xyz/replays/{user}/{date}/index.m3u8"))],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(parse("https://cozy.tv/beardson/replays/2021-11-19_1"), Some(("beardson".into(), "2021-11-19_1".into())));
        assert!(!matches("https://cozy.tv/beardson"));
    }
}
