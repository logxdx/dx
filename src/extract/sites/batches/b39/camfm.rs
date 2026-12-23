//! Cam FM, Cambridge student radio (yt-dlp's CamFMShow, CamFMEpisode): `camfm.co.uk/shows/<slug>/` lists the
//! show's listen-again episodes (`javascript:popup('/player/<id>', 'listen')`), and `camfm.co.uk/player/<id>` is one
//! episode: its `<audio>` MP3 on audio.camfm.co.uk, the show name, the air date and the blurb.

use super::common::{attrs, civil_unix, clean_html, element_by_class, link, playlist, rx, search};
use crate::extract::util::{date_from_unix, url_join};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

const BASE: &str = "https://camfm.co.uk";

enum Kind {
    Show(String),
    Episode(String),
}

fn parse(url: &str) -> Option<Kind> {
    let c = rx(r"^https?://(?:www\.)?camfm\.co\.uk/(shows|player)/([^/?#]+)").captures(url)?;
    Some(if &c[1] == "shows" { Kind::Show(c[2].to_string()) } else { Kind::Episode(c[2].to_string()) })
}

pub fn matches(url: &str) -> bool {
    parse(url).is_some()
}

/// `Aired at 21:00 Mon 14/12/2026` as Unix seconds, read as UTC like yt-dlp (UK summer time not accounted for).
fn air_time(date: &str) -> Option<i64> {
    let c = rx(r"(\d{1,2}):(\d{2})\s+\w+\s+(\d{1,2})/(\d{1,2})/(\d{4})").captures(date)?;
    civil_unix(c[5].parse().ok()?, c[4].parse().ok()?, c[3].parse().ok()?, c[1].parse().ok()?, c[2].parse().ok()?, 0)
}

struct Episode {
    title: String,
    series: Option<String>,
    date: Option<String>,
    description: Option<String>,
    thumbnail: Option<String>,
    categories: Vec<String>,
    audio: Vec<String>,
}

fn parse_episode(html: &str) -> Episode {
    let caption = element_by_class(html, "caption").unwrap_or_default();
    let series = Some(clean_html(&rx(r"<span[^<]+<[^<]+>").replace_all(&caption, ""))).filter(|s| !s.is_empty());
    let card = element_by_class(html, "card-section").unwrap_or_default();
    let date = search(&card, &[r">Aired at ([^<]+)<"]).map(|d| d.trim().to_string());
    let description = Some(clean_html(&rx(r"<b>[^<]+</b><br[^>]+/>").replace_all(&card, ""))).filter(|s| !s.is_empty());
    let title = [series.clone(), date.clone()].into_iter().flatten().collect::<Vec<_>>().join(" - ");
    let categories = rx(r#"(?s)<span[^>]+class="label"[^>]*>(.*?)</span>"#).captures_iter(&caption).map(|c| clean_html(&c[1])).collect();
    let thumbnail = search(html, &[r#"<div[^>]+class="cover-art"[^>]+style="[^"]+url\('([^']+)"#]).map(|t| url_join(BASE, &t));
    let mut audio = Vec::new();
    for m in rx(r"(?is)<audio\b[^>]*>").find_iter(html) {
        if let Some(src) = attrs(m.as_str()).get("src").filter(|s| !s.trim().is_empty()) {
            let u = url_join("https://audio.camfm.co.uk", src.trim());
            if !audio.contains(&u) {
                audio.push(u);
            }
        }
    }
    Episode { title, series, date, description, thumbnail, categories, audio }
}

fn show_episodes(html: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for c in rx(r"javascript:popup\('(/player/[^']+)', 'listen'").captures_iter(html) {
        let u = url_join(BASE, &c[1]);
        if !out.contains(&u) {
            out.push(u);
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match parse(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Show(id) => {
            let (_, html) = http.get_text(url, &[]).await?;
            let title = search(&html, &[r"<h1>([^<]+)</h1>"]).map(|t| clean_html(&t));
            let entries = show_episodes(&html).iter().map(|u| link(u)).collect();
            Ok(playlist("CamFMShow", &id, title, url, entries))
        }
        Kind::Episode(id) => {
            let (_, html) = http.get_text(url, &[]).await.map_err(|e| {
                if e.code == "NOT_FOUND" {
                    ExtractError::unavailable("Cam FM: this episode has expired from listen-again")
                } else {
                    e
                }
            })?;
            let ep = parse_episode(&html);
            // The live player page has the stream, not a recording: only listen-again pages carry an air date.
            if ep.date.is_none() || ep.audio.is_empty() {
                return Err(ExtractError::unavailable("Cam FM: no recording on this page (expired or live stream)"));
            }
            let ts = ep.date.as_deref().and_then(air_time);
            let formats = ep.audio.iter().enumerate().map(|(i, u)| {
                let mut f = Format::http(if i == 0 { "mp3" } else { "mp3-2" }, u, "mp3");
                f.vcodec = Some("none".into());
                f.acodec = Some("mp3".into());
                f
            });
            Ok(Extracted::Video(Media {
                id,
                title: if ep.title.is_empty() { "Cam FM episode".into() } else { ep.title },
                extractor: "CamFMEpisode".into(),
                webpage_url: url.into(),
                timestamp: ts,
                upload_date: ts.map(date_from_unix),
                description: ep.description,
                thumbnail: ep.thumbnail,
                channel: ep.series,
                tags: ep.categories,
                formats: formats.collect(),
                ..Default::default()
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert!(matches!(parse("https://camfm.co.uk/player/43336"), Some(Kind::Episode(i)) if i == "43336"));
        assert!(matches!(parse("https://camfm.co.uk/shows/soul-mining/"), Some(Kind::Show(s)) if s == "soul-mining"));
        assert!(!matches("https://camfm.co.uk/player/"));
        assert!(!matches("https://camfm.co.uk/news/"));
    }

    #[test]
    fn episode_page() {
        let h = r#"<audio id="player" controls
            src="https://audio.camfm.co.uk/202612142100.mp3" type="audio/mp3"></audio>
<div class="cover-art" style="background: linear-gradient(x), url('/media/shows/sha1/5b.jpg') center;">
  <div class="caption">
    Air Traffic Control&nbsp;&nbsp;&nbsp;
    <span class="label" style="color: #FFF">Experimental/Unsigned</span>
  </div>
</div>
<div class="card-section">
  <b>Aired at 21:00 Mon 14/12/2026</b><br />
  Radio static and airport ambience.
</div>"#;
        let ep = parse_episode(h);
        assert_eq!(ep.title, "Air Traffic Control - 21:00 Mon 14/12/2026");
        assert_eq!(ep.series.as_deref(), Some("Air Traffic Control"));
        assert_eq!(ep.description.as_deref(), Some("Radio static and airport ambience."));
        assert_eq!(ep.thumbnail.as_deref(), Some("https://camfm.co.uk/media/shows/sha1/5b.jpg"));
        assert_eq!(ep.categories, vec!["Experimental/Unsigned"]);
        assert_eq!(ep.audio, vec!["https://audio.camfm.co.uk/202612142100.mp3"]);
        assert_eq!(air_time("19:00 Tue 16/05/2023"), Some(1684263600));
        let s = r#"<a href="javascript:popup('/player/53555', 'listen')">x</a><a href="javascript:popup('/player/53554', 'listen')">"#;
        assert_eq!(show_episodes(s), vec!["https://camfm.co.uk/player/53555", "https://camfm.co.uk/player/53554"]);
    }
}
