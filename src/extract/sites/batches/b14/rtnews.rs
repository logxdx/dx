//! RT: news articles on `rt.com` (every MP4 the article plays, as a playlist), RT Documentary (`rtd.rt.com` films and
//! show episodes, and a show's episode list) and Ruptly (`ruptly.tv/<lang>/videos/<id>-...`, an HLS preview).

use crate::extract::util::{host, html_unescape, json_ld, meta, path_parts, jstr};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Thumbnail};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

#[derive(Debug, PartialEq)]
enum Kind {
    /// `rt.com/<section>/[<sub>/]<id>-<slug>`.
    News(String),
    /// `rtd.rt.com/(series|shows)/<show>/<episode>` or `rtd.rt.com/films/<film>`.
    Doc(String),
    /// `rtd.rt.com/(series|shows)/<show>/`.
    DocPlaylist(String),
    /// `ruptly.tv/<lang>/videos/<date>-<n>-...`.
    Ruptly(String),
}

fn kind(url: &str) -> Option<Kind> {
    let h = host(url);
    let p = path_parts(url);
    let s: Vec<&str> = p.iter().map(String::as_str).collect();
    let leading_digits = |x: &str| {
        let d: String = x.chars().take_while(|c| c.is_ascii_digit()).collect();
        (!d.is_empty()).then_some(d)
    };
    match h.as_str() {
        "rt.com" => match s.as_slice() {
            [_, x, ..] if leading_digits(x).is_some() => Some(Kind::News(leading_digits(x)?)),
            [_, _, x, ..] if leading_digits(x).is_some() => Some(Kind::News(leading_digits(x)?)),
            _ => None,
        },
        "rtd.rt.com" => {
            let path = url::Url::parse(url).ok()?.path().to_string();
            match s.as_slice() {
                ["series" | "shows", show] if path.ends_with('/') => Some(Kind::DocPlaylist(show.to_string())),
                ["series" | "shows", _, ep, ..] => Some(Kind::Doc(ep.to_string())),
                ["films", film, ..] => Some(Kind::Doc(film.to_string())),
                _ => None,
            }
        }
        "ruptly.tv" => match s.as_slice() {
            [lang, "videos", slug, ..] if lang.len() == 2 => {
                static RE: OnceLock<Regex> = OnceLock::new();
                let re = RE.get_or_init(|| Regex::new(r"^(\d+-\d+)").unwrap());
                re.captures(slug).map(|c| Kind::Ruptly(c[1].to_string()))
            }
            _ => None,
        },
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// The article's MP4 files (RT's CDN keeps them under `.../files/...<hex id>.mp4`), in page order, once each.
fn news_videos(html: &str) -> Vec<(String, String)> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"https://(?:cdnv\.rt\.com|[\w.-]+/files)/[^"'\s?]*?([a-f0-9]{16,})\.mp4"#).unwrap());
    let mut out: Vec<(String, String)> = Vec::new();
    for c in re.captures_iter(html) {
        let (u, id) = (c[0].to_string(), c[1].to_string());
        if !out.iter().any(|(_, i)| *i == id) {
            out.push((u, id));
        }
    }
    out
}

async fn news(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let (page_url, html) = http.get_text(url, &[]).await?;
    let title = meta(&html, &["og:title"]).unwrap_or_else(|| id.to_string());
    let entries: Vec<Entry> = news_videos(&html)
        .into_iter()
        .map(|(u, vid)| Entry { url: u, id: Some(vid.clone()), title: Some(vid), duration: None, uploader: None })
        .collect();
    if entries.is_empty() {
        return Err(ExtractError::unavailable("RT: this article has no video"));
    }
    Ok(Extracted::Playlist(Playlist { id: id.to_string(), title, extractor: "RTNews".into(), webpage_url: page_url, uploader: None, entries }))
}

/// The player's `'Med': [{...}]` object (JavaScript, single-quoted keys).
fn doc_media(html: &str) -> Option<Value> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"(?s)'Med'\s*:\s*\[\s*(\{.+?\})\s*\]\s*\};").unwrap());
    let js = re.captures(html)?[1].to_string();
    // A light js-to-json: single-quoted strings and bare keys.
    static Q: OnceLock<Regex> = OnceLock::new();
    let q = Q.get_or_init(|| Regex::new(r#"'((?:[^'\\]|\\.)*)'|([{,]\s*)([A-Za-z_]\w*)\s*:"#).unwrap());
    let json = q.replace_all(&js, |c: &regex::Captures| match c.get(1) {
        Some(s) => serde_json::to_string(&s.as_str().replace("\\'", "'")).unwrap_or_default(),
        None => format!("{}\"{}\":", &c[2], &c[3]),
    });
    static TRAIL: OnceLock<Regex> = OnceLock::new();
    let json = TRAIL.get_or_init(|| Regex::new(r",\s*([}\]])").unwrap()).replace_all(&json, "$1");
    serde_json::from_str(&json).ok()
}

async fn doc(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let (page_url, html) = http.get_text(url, &[]).await?;
    let media = doc_media(&html).ok_or_else(|| ExtractError::unavailable("RT Documentary: no video on this page"))?;
    let formats: Vec<Format> = media["sources"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| jstr(s, &["file"]))
        .enumerate()
        .map(|(i, f)| {
            let f = crate::extract::util::url_join(&page_url, &f);
            if f.contains(".m3u8") {
                Format::hls(&format!("hls-{i}"), &f)
            } else {
                Format::http(&format!("http-{i}"), &f, &crate::extract::util::url_ext(&f).unwrap_or_else(|| "mp4".into()))
            }
        })
        .collect();
    if formats.is_empty() {
        return Err(ExtractError::unavailable("RT Documentary: no video on this page"));
    }
    let ld = json_ld(&html).into_iter().find(|v| jstr(v, &["@type"]).as_deref() == Some("VideoObject")).unwrap_or(Value::Null);
    let thumb = jstr(&ld, &["thumbnailUrl"]).or_else(|| meta(&html, &["og:image"]));
    let ts = jstr(&ld, &["uploadDate"]).and_then(|d| crate::extract::util::unix_from_iso(&d));
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title: jstr(&ld, &["name"]).or_else(|| jstr(&media, &["title"])).map(|t| html_unescape(&t)).unwrap_or_else(|| id.to_string()),
        extractor: "RTDocumentry".into(),
        webpage_url: page_url,
        description: jstr(&ld, &["description"]).or_else(|| meta(&html, &["og:description", "description"])),
        duration: jstr(&ld, &["duration"]).and_then(|d| crate::extract::util::parse_duration(&d)),
        timestamp: ts,
        upload_date: ts.map(crate::extract::util::date_from_unix),
        thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), width: None, height: None }).collect(),
        thumbnail: thumb,
        formats,
        ..Default::default()
    }))
}

fn doc_episode_links(html: &str, show: &str) -> Vec<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"list-2__link\s*"\s*href="([^"]+)""#).unwrap());
    let mut out: Vec<String> = Vec::new();
    for c in re.captures_iter(html) {
        let u = crate::extract::util::url_join("https://rtd.rt.com/", &c[1]);
        if u.contains(show) && !out.contains(&u) {
            out.push(u);
        }
    }
    out
}

async fn doc_playlist(http: &Http, url: &str, show: &str) -> Result<Extracted> {
    let (page_url, html) = http.get_text(url, &[]).await?;
    let entries = doc_episode_links(&html, show).into_iter().map(|u| Entry { url: u, ..Default::default() }).collect();
    Ok(Extracted::Playlist(Playlist {
        id: show.to_string(),
        title: meta(&html, &["og:title"]).unwrap_or_else(|| show.to_string()),
        extractor: "RTDocumentryPlaylist".into(),
        webpage_url: page_url,
        uploader: None,
        entries,
    }))
}

async fn ruptly(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let (page_url, html) = http.get_text(url, &[]).await?;
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"preview_url"\s?:\s?"(https?://storage\.ruptly\.tv/video_projects/.+?\.m3u8)""#).unwrap());
    let m3u8 = re.captures(&html).map(|c| c[1].replace("\\/", "/")).ok_or_else(|| ExtractError::unavailable("Ruptly: no video on this page"))?;
    let thumb = meta(&html, &["og:image"]);
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title: meta(&html, &["og:title"]).unwrap_or_else(|| id.to_string()),
        extractor: "Ruptly".into(),
        webpage_url: page_url,
        description: meta(&html, &["og:description"]),
        thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), width: None, height: None }).collect(),
        thumbnail: thumb,
        formats: vec![Format::hls("hls", &m3u8)],
        ..Default::default()
    }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::News(id) => news(http, url, &id).await,
        Kind::Doc(id) => doc(http, url, &id).await,
        Kind::DocPlaylist(show) => doc_playlist(http, url, &show).await,
        Kind::Ruptly(id) => ruptly(http, url, &id).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(kind("https://www.rt.com/sport/546301-djokovic-arrives-belgrade-crowds/"), Some(Kind::News("546301".into())));
        assert_eq!(kind("https://www.rt.com/shows/in-question/535980-plot-to-assassinate-julian-assange/"), Some(Kind::News("535980".into())));
        assert_eq!(kind("https://www.rt.com/news/"), None);
        assert_eq!(kind("https://rtd.rt.com/films/escobars-hitman/"), Some(Kind::Doc("escobars-hitman".into())));
        assert_eq!(
            kind("https://rtd.rt.com/shows/the-kalashnikova-show-military-secrets-anna-knishenko/iskander-tactical-system-natos-headache/"),
            Some(Kind::Doc("iskander-tactical-system-natos-headache".into()))
        );
        assert_eq!(kind("https://rtd.rt.com/series/i-am-hacked-trailer/"), Some(Kind::DocPlaylist("i-am-hacked-trailer".into())));
        assert_eq!(
            kind("https://www.ruptly.tv/en/videos/20220112-020-Japan-Double-trouble-Tokyo-zoo-presents-adorable-panda-twins"),
            Some(Kind::Ruptly("20220112-020".into()))
        );
    }

    #[test]
    fn pages() {
        let html = r#"VideoPlayer.src = "https://mf.b37mrtl.ru/files/2022.01/61e67d5f85f540285c7d655e.mp4"; <a href="https://mf.b37mrtl.ru/files/2022.01/61e67d5f85f540285c7d655e.mp4?download=1"> https://cdnv.rt.com/files/2021.09/6152271d85f5400464496162.mp4"#;
        let v = news_videos(html);
        assert_eq!(v.len(), 2);
        assert_eq!(v[1].1, "6152271d85f5400464496162");
        let html = "var x = {'Med': [{title: 'It\\'s a film', sources: [{file: 'https://x/a.mp4', label: 'HD'},]}]};";
        let m = doc_media(html).unwrap();
        assert_eq!(jstr(&m, &["title"]).as_deref(), Some("It's a film"));
        assert_eq!(jstr(&m, &["sources", "0", "file"]).as_deref(), Some("https://x/a.mp4"));
        let html = r#"<a class="list-2__link " href="/series/i-am-hacked-trailer/ep2/">x</a><a class="list-2__link " href="/other/x/">"#;
        assert_eq!(doc_episode_links(html, "i-am-hacked-trailer"), vec!["https://rtd.rt.com/series/i-am-hacked-trailer/ep2/".to_string()]);
    }
}
