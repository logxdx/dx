//! Buzzsprout shows and episodes (`buzzsprout.com/<show>[/episodes]/<episode>-<slug>`): the show's RSS feed
//! (`feeds.buzzsprout.com/<show>.rss`), whose items are guid'ed `Buzzsprout-<episode>`.

use crate::extract::util::{host, path_parts, url_ext};
use crate::extract::{ExtractError, Extracted, Http, Result};

pub fn matches(url: &str) -> bool {
    let h = host(url);
    (h == "buzzsprout.com" || h.ends_with(".buzzsprout.com")) && h != "feeds.buzzsprout.com" && ids(url).is_some() && url_ext(url).is_none()
}

fn leading_digits(s: &str) -> Option<String> {
    let d: String = s.chars().take_while(char::is_ascii_digit).collect();
    (!d.is_empty()).then_some(d)
}

/// (show id, episode id).
fn ids(url: &str) -> Option<(String, Option<String>)> {
    let p = path_parts(url);
    let show = p.first().filter(|s| s.chars().all(|c| c.is_ascii_digit()))?.clone();
    let ep = match p.get(1).map(String::as_str) {
        Some("episodes") => p.get(2).and_then(|s| leading_digits(s)),
        Some(s) => leading_digits(s),
        None => None,
    };
    Some((show, ep))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (show, ep) = ids(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let feed_url = format!("https://feeds.buzzsprout.com/{show}.rss");
    let feed = super::feed::fetch(http, &feed_url).await?;
    if let Some(ep) = ep {
        let item = super::feed::find(&feed, &format!("Buzzsprout-{ep}"))
            .or_else(|| feed.items.iter().find(|i| i.media.as_ref().is_some_and(|m| m.0.contains(&format!("/{ep}-")) || m.0.contains(&format!("/{ep}.")))))
            .ok_or_else(|| ExtractError::unavailable(format!("Buzzsprout: episode {ep} is not in the show's feed")))?;
        let mut m = super::feed::media(&feed_url, &feed, item, "buzzsprout").ok_or_else(|| ExtractError::unavailable("Buzzsprout: no audio for this episode"))?;
        m.id = ep;
        if m.webpage_url.contains("#dx-episode=") {
            m.webpage_url = url.split('?').next().unwrap_or(url).to_string();
        }
        return Ok(Extracted::Video(m));
    }
    let mut pl = super::feed::playlist(&feed_url, &feed, "buzzsprout");
    pl.id = show;
    Ok(Extracted::Playlist(pl))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(ids("https://www.buzzsprout.com/2299135/episodes/20297650-backstory-the-feast-of-stephen"), Some(("2299135".into(), Some("20297650".into()))));
        assert_eq!(ids("https://www.buzzsprout.com/2299135/20297650"), Some(("2299135".into(), Some("20297650".into()))));
        assert_eq!(ids("https://www.buzzsprout.com/2299135"), Some(("2299135".into(), None)));
        assert!(!matches("https://www.buzzsprout.com/2299135/episodes/20297650-x.mp3"));
        assert!(!matches("https://www.buzzsprout.com/pricing"));
    }
}
