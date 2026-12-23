//! Angel Studios episodes (`angel.com/watch/<series>/episode/<uuid>/season-<n>/episode-<n>/<slug>`): the page hands
//! the player a signed HLS master; members-only and early-access titles have none without a signed-in session.

use crate::extract::util::{host, html_unescape, json_ld, jstr, meta, parse_duration, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use regex::Regex;
use serde_json::Value;

fn episode_id(url: &str) -> Option<String> {
    if host(url) != "angel.com" {
        return None;
    }
    let p = path_parts(url);
    match p.as_slice() {
        [w, _series, e, id, season, ep, _slug, ..]
            if w == "watch"
                && e == "episode"
                && season.strip_prefix("season-").is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
                && ep.strip_prefix("episode-").is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
                && id.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '-') =>
        {
            Some(id.clone())
        }
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    episode_id(url).is_some()
}

/// The signed master playlist for this episode, as the page's player data spells it (JSON-escaped).
fn master(page: &str, id: &str) -> Option<String> {
    let re = Regex::new(&format!(r#"https://api\.angelstudios\.com/streaming/{}/master\.m3u8[^"\\\s]*(?:\\u0026[^"\\\s]*)*"#, regex::escape(id))).ok()?;
    let m = re.find(page)?.as_str();
    Some(html_unescape(&m.replace("\\u0026", "&")))
}

/// Cloudinary transformations dropped from a thumbnail link (the source image).
fn source_image(u: &str) -> String {
    Regex::new(r"(/upload)/.+(/angel-app/.+)$").map(|r| r.replace(u, "$1$2").into_owned()).unwrap_or_else(|_| u.to_string())
}

fn media(page: &str, id: &str, url: &str) -> Result<Media> {
    let hls = master(page, id).ok_or_else(|| {
        ExtractError::login("Angel: this title is for Angel Guild members or in early access; sign in and pass --cookies")
    })?;
    let ld: Option<Value> = json_ld(page).into_iter().find(|v| matches!(v["@type"].as_str(), Some("TVEpisode" | "Movie" | "VideoObject")));
    let ld = ld.unwrap_or(Value::Null);
    let title = meta(page, &["og:title"])
        .map(|t| t.trim_start_matches("Watch ").trim_end_matches(" on Angel").to_string())
        .or_else(|| jstr(&ld, &["name"]))
        .unwrap_or_else(|| id.to_string());
    Ok(Media {
        id: id.to_string(),
        title,
        extractor: "Angel".into(),
        webpage_url: url.to_string(),
        description: meta(page, &["og:description", "description"]).or_else(|| jstr(&ld, &["description"])),
        duration: jstr(&ld, &["duration"]).or_else(|| jstr(&ld, &["timeRequired"])).and_then(|d| parse_duration(&d)),
        thumbnail: meta(page, &["og:image"]).or_else(|| jstr(&ld, &["image"])).map(|t| source_image(&t)),
        playlist: jstr(&ld, &["partOfSeries", "name"]),
        formats: vec![Format::hls("hls", &hls)],
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = episode_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http.get_text(url, &[]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("Angel: no such episode"),
        _ => e,
    })?;
    Ok(Extracted::Video(media(&page, &id, url)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(
            episode_id("https://www.angel.com/watch/tuttle-twins/episode/2f3d0382-ea82-4cdc-958e-84fbadadc710/season-1/episode-1/when-laws-give-you-lemons").as_deref(),
            Some("2f3d0382-ea82-4cdc-958e-84fbadadc710")
        );
        assert!(matches("https://www.angel.com/watch/the-chosen/episode/8dfb714d-bca5-4812-8125-24fb9514cd10/season-1/episode-1/i-have-called-you-by-name"));
        assert!(!matches("https://www.angel.com/watch/the-chosen"));
    }

    #[test]
    fn page() {
        let p = r#"<meta property="og:title" content="Watch Tuttle Twins S1E1: Lemons on Angel"/>
            <script>x = "{\"src\":\"https://api.angelstudios.com/streaming/abc-1/master.m3u8?ts=1&v=5&s=a%2Fb%3D\"}"</script>"#;
        let m = media(p, "abc-1", "https://u").unwrap();
        assert_eq!(m.title, "Tuttle Twins S1E1: Lemons");
        assert_eq!(m.formats[0].url, "https://api.angelstudios.com/streaming/abc-1/master.m3u8?ts=1&v=5&s=a%2Fb%3D");
        assert_eq!(media("<html></html>", "abc-1", "https://u").unwrap_err().code, "LOGIN_REQUIRED");
        assert_eq!(
            source_image("https://images.angelstudios.com/image/upload/b_rgb:000000,h_630/v1/angel-app:x/angel-app/tuttle/x.jpg"),
            "https://images.angelstudios.com/image/upload/angel-app/tuttle/x.jpg"
        );
    }
}
