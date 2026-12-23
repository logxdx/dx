//! Megaphone embedded podcast players (`player.megaphone.fm/<ID>`), as yt-dlp's Megaphone extractor: the page's
//! `og:audio:*` tags and its `var episode = {...}` blob (the MP3 link and duration).

use super::common::{audio_format, clean_podcast_url, js_object_after, media, rx};
use crate::extract::util::{html_title, host, jnum, jstr, meta, path_parts};
use crate::extract::{ExtractError, Extracted, Http, Result};

fn episode_id(url: &str) -> Option<String> {
    if host(url) != "player.megaphone.fm" {
        return None;
    }
    // `player.megaphone.fm/GLT9749789991`, also `player.megaphone.fm/?e=GLT...` as the oEmbed link spells it.
    let id = path_parts(url).into_iter().next().or_else(|| crate::extract::util::query_param(url, "e"))?;
    let id: String = id.chars().take_while(|c| c.is_ascii_uppercase() || c.is_ascii_digit()).collect();
    (!id.is_empty()).then_some(id)
}

pub fn matches(url: &str) -> bool {
    episode_id(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = episode_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let page = format!("https://player.megaphone.fm/{id}");
    let (_, html) = http.get_text(&page, &[]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable(format!("Megaphone: no episode {id}")),
        _ => e,
    })?;
    let ep = js_object_after(&html, &rx(r"var\s+episode\s*=")).unwrap_or_default();
    let src = jstr(&ep, &["mediaUrl"])
        .or_else(|| meta(&html, &["og:audio:secure_url", "og:audio"]))
        .ok_or_else(|| ExtractError::unavailable("Megaphone: the player gave no audio link"))?;
    let src = clean_podcast_url(&crate::extract::util::url_join("https://player.megaphone.fm/", &src));
    let title = meta(&html, &["og:audio:title", "og:title"]).or_else(|| html_title(&html)).unwrap_or_else(|| id.clone());
    let mut m = media("megaphone.fm", &id, &title, &page);
    m.uploader = meta(&html, &["og:audio:artist"]);
    m.thumbnail = meta(&html, &["og:image"]);
    m.duration = jnum(&ep, &["duration"]);
    m.formats = vec![audio_format("mp3", &src, None)];
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids() {
        assert_eq!(episode_id("https://player.megaphone.fm/GLT9749789991").as_deref(), Some("GLT9749789991"));
        assert_eq!(episode_id("https://player.megaphone.fm/GLT9749789991?light=true").as_deref(), Some("GLT9749789991"));
        assert_eq!(episode_id("https://player.megaphone.fm/?e=ADV123").as_deref(), Some("ADV123"));
        assert_eq!(episode_id("https://megaphone.fm/GLT9749789991"), None);
        assert_eq!(episode_id("https://player.megaphone.fm/"), None);
    }
}
