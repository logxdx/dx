//! Agora: Wyborcza videos (`wyborcza.pl/video/<id>`, `/api-video/<id>`: MP4 files and DASH under the video API's
//! redirector), Wyborcza and Wysokie Obcasy podcasts (`wyborcza.pl/podcast/0,172673.html?podcast=<id>`; without an id
//! the TOK FM series behind them), TOK FM podcasts (`audycje.tokfm.pl/podcast/<id>`: MP3 from the radioagora API) and
//! TOK FM series (`audycje.tokfm.pl/audycja/<id>`) as playlists.

use crate::extract::util::{jnum, jstr, parse_duration};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

#[derive(Debug, PartialEq)]
enum Target {
    Video(String),
    /// Podcast id (None: the whole series), and whether it is a Wysokie Obcasy one.
    WyborczaPodcast(Option<String>, bool),
    TokPodcast(String),
    TokAudition(String),
}

fn target(url: &str) -> Option<Target> {
    static VIDEO: OnceLock<Regex> = OnceLock::new();
    static POD: OnceLock<Regex> = OnceLock::new();
    static TOKP: OnceLock<Regex> = OnceLock::new();
    static TOKA: OnceLock<Regex> = OnceLock::new();
    let video = VIDEO.get_or_init(|| Regex::new(r"^https?://wyborcza\.pl/(?:api-)?video/(\d+)").unwrap());
    if let Some(c) = video.captures(url) {
        return Some(Target::Video(c[1].to_string()));
    }
    let pod = POD.get_or_init(|| {
        Regex::new(r"^https?://(?:www\.)?(?:wyborcza\.pl/podcast(?:/0,172673\.html)?|wysokieobcasy\.pl/wysokie-obcasy/0,176631\.html)(?:\?(?:[^&#]+?&)*podcast=(\d+))?(?:[?#&]|$)").unwrap()
    });
    if let Some(c) = pod.captures(url) {
        return Some(Target::WyborczaPodcast(c.get(1).map(|m| m.as_str().to_string()), url.contains("wysokieobcasy.pl/")));
    }
    let tokp = TOKP.get_or_init(|| Regex::new(r"^https?://audycje\.tokfm\.pl/podcast/(\d+)").unwrap());
    if let Some(c) = tokp.captures(url) {
        return Some(Target::TokPodcast(c[1].to_string()));
    }
    let toka = TOKA.get_or_init(|| Regex::new(r"^https?://audycje\.tokfm\.pl/audycja/(\d+)").unwrap());
    toka.captures(url).map(|c| Target::TokAudition(c[1].to_string()))
}

pub fn matches(url: &str) -> bool {
    target(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match target(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Target::Video(id) => video(http, &id).await,
        Target::WyborczaPodcast(None, wo) => audition(http, if wo { "395" } else { "334" }).await,
        Target::WyborczaPodcast(Some(id), wo) => wyborcza_podcast(http, url, &id, wo).await,
        Target::TokPodcast(id) => tok_podcast(http, &id).await,
        Target::TokAudition(id) => audition(http, &id).await,
    }
}

fn video_formats(meta: &Value) -> Vec<Format> {
    let base = format!(
        "{}{}",
        jstr(meta, &["redirector"]).unwrap_or_default().replace("http://", "https://"),
        jstr(meta, &["basePath"]).unwrap_or_default()
    );
    static H: OnceLock<Regex> = OnceLock::new();
    let h = H.get_or_init(|| Regex::new(r"p(\d+)[a-z]+\.mp4$").unwrap());
    let mut out = Vec::new();
    for q in ["standard", "high"] {
        let Some(file) = jstr(meta, &["files", q]).filter(|f| !f.is_empty()) else { continue };
        let mut f = Format::http(q, &format!("{base}{file}"), "mp4");
        f.height = h.captures(&file).and_then(|c| c[1].parse().ok());
        out.push(f);
    }
    if let Some(d) = jstr(meta, &["files", "dash"]).filter(|f| !f.is_empty()) {
        out.push(Format::dash("dash", &format!("{base}{d}")));
    }
    out
}

async fn video(http: &Http, id: &str) -> Result<Extracted> {
    let meta = http.get_json(&format!("https://wyborcza.pl/api-video/{id}"), &[]).await?;
    let formats = video_formats(&meta);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Wyborcza: this video has no files"));
    }
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title: jstr(&meta, &["title"]).map(|t| t.trim().to_string()).unwrap_or_else(|| id.to_string()),
        extractor: "wyborcza:video".into(),
        webpage_url: format!("https://wyborcza.pl/video/{id}"),
        description: jstr(&meta, &["lead"]).map(|l| l.trim().to_string()).filter(|l| !l.is_empty()),
        uploader: jstr(&meta, &["signature"]),
        thumbnail: jstr(&meta, &["imageUrl"]),
        duration: jnum(&meta, &["duration"]),
        formats,
        ..Default::default()
    }))
}

const PL_MONTHS: [&str; 12] = ["stycznia", "lutego", "marca", "kwietnia", "maja", "czerwca", "lipca", "sierpnia", "września", "października", "listopada", "grudnia"];
const PL_MONTHS_NOM: [&str; 12] = ["styczeń", "luty", "marzec", "kwiecień", "maj", "czerwiec", "lipiec", "sierpień", "wrzesień", "październik", "listopad", "grudzień"];

/// `21 grudnia 2026` as `20261221`.
fn pl_date(s: &str) -> Option<String> {
    let mut it = s.split_whitespace();
    let (d, m, y) = (it.next()?, it.next()?.to_lowercase(), it.next()?);
    let month = PL_MONTHS.iter().position(|x| *x == m).or_else(|| PL_MONTHS_NOM.iter().position(|x| *x == m))? + 1;
    let day: u32 = d.parse().ok()?;
    (y.len() == 4 && y.chars().all(|c| c.is_ascii_digit())).then(|| format!("{y}{month:02}{day:02}"))
}

async fn wyborcza_podcast(http: &Http, url: &str, id: &str, wo: bool) -> Result<Extracted> {
    let mut api = format!("https://wyborcza.pl/api/podcast?guid={id}");
    if wo {
        api.push_str("&type=wo");
    }
    let meta = http.get_json(&api, &[]).await?;
    // The API answers an unknown guid with its latest episode.
    if jstr(&meta, &["guid"]).is_some_and(|g| g != id) {
        return Err(ExtractError::unavailable(format!("Wyborcza: podcast {id} no longer exists")));
    }
    let mp3 = jstr(&meta, &["url"]).ok_or_else(|| ExtractError::unavailable("Wyborcza: this podcast has no audio"))?;
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title: jstr(&meta, &["title"]).unwrap_or_else(|| id.to_string()),
        extractor: "WyborczaPodcast".into(),
        webpage_url: url.to_string(),
        description: jstr(&meta, &["description"]),
        thumbnail: jstr(&meta, &["imageUrl"]),
        duration: jstr(&meta, &["duration"]).and_then(|d| parse_duration(&d)),
        uploader: jstr(&meta, &["author"]),
        upload_date: jstr(&meta, &["publishedDate"]).and_then(|d| pl_date(&d)),
        formats: vec![Format::http("mp3", &mp3, "mp3").audio_only("mp3")],
        ..Default::default()
    }))
}

/// A random version 4 UUID (the app's device id).
fn uuid4() -> String {
    let mut x = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(1) | 1;
    let mut b = [0u8; 16];
    for byte in b.iter_mut() {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        *byte = (x >> 24) as u8;
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
}

async fn tok_podcast(http: &Http, id: &str) -> Result<Extracted> {
    let meta = http.get_json(&format!("https://audycje.tokfm.pl/getp/3{id}"), &[]).await?;
    let meta = meta.get(0).cloned().ok_or_else(|| ExtractError::unavailable("TOK FM: no such podcast"))?;
    let song = http
        .get_json(&format!("https://api.podcast.radioagora.pl/api4/getSongUrl?podcast_id={id}&device_id={}&ppre=false&audio=mp3", uuid4()), &[])
        .await?;
    let mp3 = jstr(&song, &["link_ssl"])
        .or_else(|| jstr(&song, &["link"]))
        .ok_or_else(|| ExtractError::login(format!("TOK FM: {}", jstr(&song, &["message"]).unwrap_or_else(|| "this podcast needs TOK FM Premium".into()))))?;
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title: jstr(&meta, &["podcast_name"]).unwrap_or_else(|| id.to_string()),
        extractor: "tokfm:podcast".into(),
        webpage_url: jstr(&meta, &["podcast_url"]).unwrap_or_else(|| format!("https://audycje.tokfm.pl/podcast/{id}")),
        channel: jstr(&meta, &["series_name"]),
        thumbnail: jstr(&meta, &["podcast_img"]),
        formats: vec![Format::http("mp3", &mp3, "mp3").audio_only("mp3")],
        ..Default::default()
    }))
}

async fn audition(http: &Http, id: &str) -> Result<Extracted> {
    let data = http.get_json(&format!("https://api.podcast.radioagora.pl/api4/getSeries?series_id={id}"), &[]).await?;
    let data = data.get(0).cloned().ok_or_else(|| ExtractError::unavailable("TOK FM: no such series"))?;
    let mut entries = Vec::new();
    for page in 0..200 {
        let list = http
            .get_json(
                &format!("https://api.podcast.radioagora.pl/api4/getPodcasts?series_id={id}&limit=30&offset={page}&with_guests=true&with_leaders_for_mobile=true"),
                &[],
            )
            .await?;
        let items = list.as_array().cloned().unwrap_or_default();
        for p in &items {
            let Some(u) = jstr(p, &["podcast_sharing_url"]) else { continue };
            entries.push(Entry {
                url: u,
                id: jstr(p, &["podcast_id"]).or_else(|| jnum(p, &["podcast_id"]).map(|n| (n as u64).to_string())),
                title: jstr(p, &["podcast_name"]),
                ..Default::default()
            });
        }
        if items.len() < 30 {
            break;
        }
    }
    Ok(Extracted::Playlist(Playlist {
        id: id.to_string(),
        title: jstr(&data, &["series_name"]).unwrap_or_else(|| id.to_string()),
        extractor: "tokfm:audition".into(),
        webpage_url: format!("https://audycje.tokfm.pl/audycja/{id}"),
        uploader: None,
        entries,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(target("https://wyborcza.pl/video/26207634"), Some(Target::Video("26207634".into())));
        assert_eq!(target("https://wyborcza.pl/api-video/26207634"), Some(Target::Video("26207634".into())));
        assert_eq!(
            target("https://wyborcza.pl/podcast/0,172673.html?podcast=100720#S.main_topic-K.C-B.6-L.1.podcast"),
            Some(Target::WyborczaPodcast(Some("100720".into()), false))
        );
        assert_eq!(
            target("https://www.wysokieobcasy.pl/wysokie-obcasy/0,176631.html?podcast=100673"),
            Some(Target::WyborczaPodcast(Some("100673".into()), true))
        );
        assert_eq!(target("https://wyborcza.pl/podcast"), Some(Target::WyborczaPodcast(None, false)));
        assert_eq!(target("https://www.wysokieobcasy.pl/wysokie-obcasy/0,176631.html"), Some(Target::WyborczaPodcast(None, true)));
        assert_eq!(
            target("https://audycje.tokfm.pl/podcast/91275,-Systemowy-rasizm-Czy-zamieszki-w-USA"),
            Some(Target::TokPodcast("91275".into()))
        );
        assert_eq!(target("https://audycje.tokfm.pl/audycja/218,Analizy"), Some(Target::TokAudition("218".into())));
        assert_eq!(target("https://wyborcza.pl/7,75398,1,x.html"), None);
    }

    #[test]
    fn parsing() {
        let meta: Value = serde_json::from_str(r#"{"basePath":"/4/26207/26207634/","redirector":"http://rv.im-g.pl",
            "files":{"high":"26207634_BORNAR_p576high.mp4","standard":"26207634_BORNAR_p360standard.mp4","dash":"26207634.mpd"}}"#).unwrap();
        let f = video_formats(&meta);
        assert_eq!(f.len(), 3);
        assert_eq!(f[0].url, "https://rv.im-g.pl/4/26207/26207634/26207634_BORNAR_p360standard.mp4");
        assert_eq!(f[0].height, Some(360));
        assert_eq!(f[1].height, Some(576));
        assert_eq!(pl_date("21 grudnia 2026").as_deref(), Some("20261221"));
        assert_eq!(pl_date("1 maja 2020").as_deref(), Some("20200501"));
        assert_eq!(pl_date("x"), None);
        let u = uuid4();
        assert_eq!(u.len(), 36);
        assert_eq!(&u[14..15], "4");
    }
}
