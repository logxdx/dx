//! Moviepilot trailers (`moviepilot.de/movies/<slug>[/trailer|/...]`): the movie's trailer page names a Dailymotion
//! video, extracted with dx's Dailymotion extractor under the movie's title and summary (as yt-dlp's
//! `url_transparent`).

use super::common::{next_data, search};
use crate::extract::sites::dailymotion;
use crate::extract::util::jstr;
use crate::extract::{ExtractError, Extracted, Http, Result};

fn slug(url: &str) -> Option<String> {
    search(url, &[r"^https?://(?:www\.)?moviepilot\.de/movies/([^/?#]+)"])
}

pub fn matches(url: &str) -> bool {
    slug(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let slug = slug(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http.get_text(&format!("https://www.moviepilot.de/movies/{slug}/trailer"), &[]).await?;
    let data = next_data(&page).ok_or_else(|| ExtractError::parse("Moviepilot: no page data"))?;
    let clip = &data["props"]["initialProps"]["pageProps"];
    let remote = jstr(clip, &["video", "remoteId"]).ok_or_else(|| ExtractError::unavailable("Moviepilot: no trailer for this movie"))?;
    let dm = format!("https://www.dailymotion.com/video/{remote}");
    match dailymotion::extract(http, &dm).await? {
        Extracted::Video(mut m) => {
            if let Some(t) = jstr(clip, &["title"]) {
                m.title = t;
            }
            if let Some(d) = jstr(clip, &["summary"]) {
                m.description = Some(d);
            }
            Ok(Extracted::Video(m))
        }
        other => Ok(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(slug("https://www.moviepilot.de/movies/interstellar-2/").as_deref(), Some("interstellar-2"));
        assert_eq!(slug("https://www.moviepilot.de/movies/interstellar-2/kinoprogramm/berlin").as_deref(), Some("interstellar-2"));
        assert_eq!(slug("https://moviepilot.de/movies/queen-slim/trailer").as_deref(), Some("queen-slim"));
        assert!(slug("https://www.moviepilot.de/serie/x").is_none());
    }
}
