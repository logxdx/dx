//! Polskie Radio: an article's recordings, on the old sites (`polskieradio.pl/<n>/<n>/Artykul/<id>`,
//! `polskieradio24.pl/...`) and the new ones (`<station>.polskieradio.pl/artykul/<id>`, `radiokierowcow.pl/artykul/<id>`);
//! a programme's episodes (`<station>.polskieradio.pl/audycje/<id>`, `polskieradio.pl/<station>/audycje/<slug>,<id>`);
//! an old category or tag page (`polskieradio.pl/<n>/<n>`, `polskieradio.pl/<name>/Tag<n>`); a live station
//! (`player.polskieradio.pl/anteny/<station>`); and a podcast or one of its episodes (`podcasty.polskieradio.pl/...`).
//!
//! The recordings of an article or programme are playlist entries `<page>#dx-item=<id>`, read back from the page.

use super::common::{clean, item_link, search, search_all, split_item};
use crate::extract::util::{abs_url, date_from_unix, html_unescape, jnum, jpath, jstr, meta, unix_from_iso, url_join};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::{json, Value};

const LP3_KEY: &str = "9bf6c5a2-a7d0-4980-9ed7-a3f7291f2a81";
const PODCAST_API: &str = "https://apipodcasts.polskieradio.pl/api";

#[derive(Debug, PartialEq)]
enum Kind {
    Legacy(String),
    Article(String),
    Audition(String),
    Category(String),
    Player(String),
    PodcastList(String),
    Podcast(String),
}

fn cap(pat: &str, url: &str) -> Option<String> {
    crate::extract::util::regex_cached(pat).ok()?.captures(url).map(|c| c[1].to_string())
}

fn kind(url: &str) -> Option<Kind> {
    let url = url.split('#').next().unwrap_or(url);
    if let Some(id) = cap(r"^https?://(?:www\.)?polskieradio(?:24)?\.pl/\d+/\d+/[Aa]rtykul/(\d+)", url) {
        return Some(Kind::Legacy(id));
    }
    if let Some(id) = cap(r"^https?://(?:[^/]+\.)?(?:polskieradio(?:24)?|radiokierowcow)\.pl/artykul/(\d+)", url) {
        return Some(Kind::Article(id));
    }
    if let Some(id) = cap(r"^https?://(?:[^/]+\.)?polskieradio\.pl/audycj[ae]/(\d+)", url)
        .or_else(|| cap(r"^https?://(?:www\.)?polskieradio\.pl/[\w-]+/audycj[ae]/[^/?#]*?,(\d+)(?:[/?#]|$)", url))
    {
        return Some(Kind::Audition(id));
    }
    if let Some(id) = cap(r"^https?://(?:www\.)?polskieradio\.pl/(?:\d+(?:,[^/]+)?/|[^/]+/Tag)(\d+)", url) {
        return Some(Kind::Category(id));
    }
    if let Some(id) = cap(r"^https?://player\.polskieradio\.pl/anteny/([^/?#]+)", url) {
        return Some(Kind::Player(id));
    }
    if let Some(id) = cap(r"^https?://podcasty\.polskieradio\.pl/podcast/(\d+)", url) {
        return Some(Kind::PodcastList(id));
    }
    cap(r"^https?://podcasty\.polskieradio\.pl/track/([a-f\d]{8}(?:-[a-f\d]{4}){4}[a-f\d]{8})", url).map(Kind::Podcast)
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// One recording of an article.
#[derive(Debug, Clone, Default)]
struct Rec {
    id: String,
    url: String,
    title: Option<String>,
    duration: Option<f64>,
    audio: bool,
    /// The uploaded file's extension, for links that end in `.file`.
    ext: Option<String>,
}

/// The players (`data-media="{...}"`) of an HTML fragment.
fn player_recs(html: &str) -> Vec<Rec> {
    let re = crate::extract::util::regex_cached(r#"<[^>]+data-media="?(\{[^>]+\})"?"#).unwrap();
    let mut out: Vec<Rec> = Vec::new();
    for c in re.captures_iter(html) {
        let Ok(m) = serde_json::from_str::<Value>(&html_unescape(&c[1])) else { continue };
        let (Some(file), Some(desc)) = (jstr(&m, &["file"]), jstr(&m, &["desc"])) else { continue };
        let u = abs_url(&file);
        if out.iter().any(|r| r.url == u) {
            continue;
        }
        let title = url::form_urlencoded::parse(format!("x={}", desc.replace('+', "%2B")).as_bytes()).next().map(|(_, v)| v.into_owned());
        out.push(Rec {
            id: jstr(&m, &["id"]).unwrap_or_default(),
            url: u,
            title: title.filter(|t| !t.is_empty()),
            duration: jnum(&m, &["length"]),
            audio: jstr(&m, &["provider"]).as_deref() == Some("audio"),
            ext: None,
        });
    }
    out
}

fn next_data(page: &str) -> Option<Value> {
    let raw = search(page, &[r#"(?s)<script[^>]+id="__NEXT_DATA__"[^>]*>(.*?)</script>"#])?;
    serde_json::from_str(&raw).ok()
}

fn rec_format(r: &Rec) -> Format {
    let ext = r
        .ext
        .clone()
        .or_else(|| crate::extract::util::url_ext(&r.url).filter(|e| e != "file"))
        .unwrap_or_else(|| if r.audio { "mp3".into() } else { "mp4".into() });
    let f = Format::http("http", &r.url, &ext);
    if r.audio {
        f.audio_only(&ext)
    } else {
        f
    }
}

struct Page {
    id: String,
    title: String,
    description: Option<String>,
    timestamp: Option<i64>,
    thumbnail: Option<String>,
    recs: Vec<Rec>,
}

/// The article's recordings as a playlist, or the one `item` names as a video.
fn article_result(p: Page, page_url: &str, item: Option<String>, extractor: &str) -> Result<Extracted> {
    if let Some(item) = item {
        let r = p.recs.iter().find(|r| r.id == item).ok_or_else(|| ExtractError::unavailable("Polskie Radio: this recording is no longer in the article"))?;
        return Ok(Extracted::Video(Media {
            id: r.id.clone(),
            title: r.title.clone().unwrap_or_else(|| p.title.clone()),
            extractor: extractor.into(),
            webpage_url: page_url.into(),
            description: p.description.clone(),
            duration: r.duration,
            timestamp: p.timestamp,
            upload_date: p.timestamp.map(date_from_unix),
            thumbnail: p.thumbnail.clone(),
            formats: vec![rec_format(r)],
            ..Default::default()
        }));
    }
    if p.recs.is_empty() {
        return Err(ExtractError::unavailable("Polskie Radio: no recordings in this article"));
    }
    Ok(Extracted::Playlist(Playlist {
        id: p.id,
        title: p.title,
        extractor: extractor.into(),
        webpage_url: page_url.into(),
        uploader: None,
        entries: p
            .recs
            .iter()
            .map(|r| Entry { url: item_link(page_url, &r.id), id: Some(r.id.clone()), title: r.title.clone(), duration: r.duration, uploader: None })
            .collect(),
    }))
}

async fn legacy(http: &Http, url: &str, id: &str, item: Option<String>) -> Result<Extracted> {
    let (final_url, page) = http.get_text(url, &[]).await?;
    if final_url != url {
        if let Some(Kind::Article(_)) = kind(&final_url) {
            return Box::pin(article(http, &final_url, item)).await;
        }
    }
    let content = search(&page, &[r#"(?s)<div[^>]+class="\s*this-article\s*"[^>]*>(.+?)<div[^>]+class="tags"[^>]*>"#]);
    let timestamp = search(&page, &[r#"(?s)<span[^>]+id="datetime2"[^>]*>(.+?)</span>"#]).and_then(|t| super::common::loose_ts(&html_unescape(t.trim())));
    let title = meta(&page, &["og:title"]).map(|t| t.trim().to_string()).unwrap_or_else(|| id.to_string());
    let description = meta(&page, &["og:description"]).map(|d| d.replace('\u{a0}', " ").trim().to_string());
    let thumbnail = meta(&page, &["og:image"]);
    let Some(content) = content else {
        let src = search(&page, &[r"source:\s*'(//static\.prsa\.pl/[^']+)'"]).ok_or_else(|| ExtractError::unavailable("Polskie Radio: no recording on this page"))?;
        let r = Rec { id: id.to_string(), url: abs_url(&src), audio: true, ..Default::default() };
        return Ok(Extracted::Video(Media {
            id: id.to_string(),
            title,
            extractor: "polskieradio:legacy".into(),
            webpage_url: url.into(),
            description,
            timestamp,
            upload_date: timestamp.map(date_from_unix),
            thumbnail,
            formats: vec![rec_format(&r)],
            ..Default::default()
        }));
    };
    let p = Page { id: id.to_string(), title, description, timestamp, thumbnail, recs: player_recs(&content) };
    article_result(p, url, item, "polskieradio:legacy")
}

async fn article(http: &Http, url: &str, item: Option<String>) -> Result<Extracted> {
    let Some(Kind::Article(id)) = kind(url) else { return Err(ExtractError::unsupported(url)) };
    let (_, page) = http.get_text(url, &[]).await?;
    let nd = next_data(&page).ok_or_else(|| ExtractError::parse("Polskie Radio: no article data on the page"))?;
    let pp = &nd["props"]["pageProps"];
    let a = [jpath(pp, &["data", "articleData"]), jpath(pp, &["post"]), jpath(pp, &["data"])]
        .into_iter()
        .flatten()
        .find(|v| v.is_object() && v.get("title").is_some())
        .ok_or_else(|| ExtractError::unavailable("Polskie Radio: no article here"))?;
    let title = jstr(a, &["title"]).map(|t| t.trim().to_string()).unwrap_or_else(|| id.clone());
    let uuid = crate::extract::util::regex_cached(r"([a-f\d]{8}-(?:[a-f\d]{4}-){3}[a-f\d]{12})").unwrap();
    let mut recs: Vec<Rec> = a["attachments"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|e| jstr(e, &["fileType"]).as_deref() == Some("Audio"))
        .filter_map(|e| {
            let file = jstr(e, &["file"])?;
            let ext = jstr(e, &["fileName"]).and_then(|n| n.rsplit_once('.').map(|(_, x)| x.to_ascii_lowercase()));
            Some(Rec {
                id: uuid.captures(&file)?[1].to_string(),
                url: file,
                title: jstr(e, &["description"]).map(|d| d.trim().to_string()).filter(|d| !d.is_empty()).or_else(|| Some(title.clone())),
                audio: true,
                ext: ext.filter(|x| x.len() <= 4 && x.chars().all(|c| c.is_ascii_alphanumeric())),
                ..Default::default()
            })
        })
        .collect();
    if recs.is_empty() {
        recs = player_recs(&jstr(a, &["content"]).unwrap_or_default());
    }
    let ts = jstr(a, &["datePublic"]).and_then(|d| unix_from_iso(&d));
    let p = Page { id: id.clone(), title, description: jstr(a, &["lead"]).and_then(|l| clean(&l)), timestamp: ts, thumbnail: meta(&page, &["og:image"]), recs };
    article_result(p, url, item, "PolskieRadio")
}

async fn lp3(http: &Http, path: &str, cat: &str, size: u32, skip: u32) -> Result<Vec<Value>> {
    let d = http
        .get_json(&format!("https://lp3test.polskieradio.pl/{path}?categoryId={cat}&PageSize={size}&skip={skip}&format=400"), &[("x-api-key", LP3_KEY)])
        .await?;
    Ok(d["data"].as_array().cloned().unwrap_or_default())
}

fn episode_media(ep: &Value, page_url: &str) -> Option<Media> {
    let file = jstr(ep, &["file"])?;
    let id = jstr(ep, &["id"])?;
    let ts = jstr(ep, &["datePublic"]).and_then(|d| unix_from_iso(&d));
    Some(Media {
        title: jstr(ep, &["title"]).unwrap_or_else(|| id.clone()),
        id,
        extractor: "polskieradio:audition".into(),
        webpage_url: page_url.into(),
        duration: jnum(ep, &["duration"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        channel: jstr(ep, &["categoryName"]),
        formats: vec![Format::http("http", &file, "mp3").audio_only("mp3")],
        ..Default::default()
    })
}

async fn audition(http: &Http, url: &str, id: &str, item: Option<String>) -> Result<Extracted> {
    if let Some(item) = item {
        for skip in 0..1000 {
            let page = lp3(http, "AudioArticle/GetListByCategoryId", id, 10, skip).await?;
            if page.is_empty() {
                break;
            }
            if let Some(ep) = page.iter().find(|e| jstr(e, &["id"]).as_deref() == Some(item.as_str())) {
                if ep["isGeoblocked"].as_bool() == Some(true) && jstr(ep, &["file"]).is_none() {
                    return Err(ExtractError::new("GEO_BLOCKED", "Polskie Radio: this episode plays only in Poland"));
                }
                return episode_media(ep, url).map(Extracted::Video).ok_or_else(|| ExtractError::unavailable("Polskie Radio: this episode has no audio"));
            }
        }
        return Err(ExtractError::unavailable("Polskie Radio: this episode is no longer listed"));
    }
    let (_, page) = http.get_text(url, &[]).await?;
    let props = next_data(&page).map(|n| {
        let pp = n["props"]["pageProps"].clone();
        if pp["data"].is_object() {
            pp["data"].clone()
        } else {
            pp
        }
    });
    let mut entries = Vec::new();
    for skip in 0..1000 {
        let eps = lp3(http, "AudioArticle/GetListByCategoryId", id, 10, skip).await?;
        if eps.is_empty() {
            break;
        }
        for ep in &eps {
            let Some(eid) = jstr(ep, &["id"]) else { continue };
            entries.push(Entry { url: item_link(url, &eid), id: Some(eid), title: jstr(ep, &["title"]), duration: jnum(ep, &["duration"]), uploader: None });
        }
    }
    if entries.is_empty() {
        for skip in 0..1000 {
            let arts = lp3(http, "Article/GetListByCategoryId", id, 9, skip).await?;
            if arts.is_empty() {
                break;
            }
            for a in &arts {
                let Some(u) = jstr(a, &["url"]) else { continue };
                entries.push(Entry { url: url_join(url, &u), id: jstr(a, &["id"]), title: jstr(a, &["shortTitle"]), ..Default::default() });
            }
        }
    }
    let title = props
        .as_ref()
        .and_then(|p| jstr(p, &["details", "name"]))
        .or_else(|| meta(&page, &["og:title"]).map(|t| t.split(" - ").next().unwrap_or(&t).trim().to_string()))
        .unwrap_or_else(|| id.to_string());
    Ok(Extracted::Playlist(Playlist { id: id.to_string(), title, extractor: "polskieradio:audition".into(), webpage_url: url.into(), uploader: None, entries }))
}

async fn category(http: &Http, url: &str, id: &str, item: Option<String>) -> Result<Extracted> {
    let (final_url, page) = http.get_text(url, &[]).await?;
    if let Some(Kind::Audition(aid)) = kind(&final_url) {
        return audition(http, &final_url, &aid, item).await;
    }
    let title = search(&page, &[r"<title>([^<]+?)(?: - [^<]+ - [^<]+| w [Pp]olskie[Rr]adio\.pl\s*)</title>"]).map(|t| html_unescape(t.trim()));
    let art = crate::extract::util::regex_cached(r#"(?s)<article[^>]+>.*?<a[^>]+href=["']((?:(?:https?)?://[^/]+)?/\d+/\d+/Artykul/(\d+)[^"']*)["'][^>]*>.*?</article>"#).unwrap();
    let next = crate::extract::util::regex_cached(r#"<div[^>]+class=["']next["'][^>]*>\s*<a[^>]+href="([^"]+)""#).unwrap();
    let mut entries: Vec<Entry> = Vec::new();
    let mut content = page;
    let mut seen_pages = vec![final_url.clone()];
    for _ in 0..100 {
        for c in art.captures_iter(&content) {
            let u = url_join(&final_url, &html_unescape(&c[1]));
            if !entries.iter().any(|e| e.url == u) {
                entries.push(Entry { url: u, id: Some(c[2].to_string()), ..Default::default() });
            }
        }
        for raw in search_all(&content, r"<span data-media=(\{[^ ]+\})") {
            let Ok(m) = serde_json::from_str::<Value>(&html_unescape(&raw)) else { continue };
            let Some(file) = jstr(&m, &["file"]) else { continue };
            let dec = |s: Option<String>| s.and_then(|s| url::form_urlencoded::parse(format!("x={}", s.replace('+', "%2B")).as_bytes()).next().map(|(_, v)| v.into_owned()));
            entries.push(Entry {
                url: abs_url(&file),
                id: jstr(&m, &["uid"]),
                title: dec(jstr(&m, &["title"])),
                duration: jnum(&m, &["length"]),
                uploader: None,
            });
        }
        // Only plain "next page" links are followed (the tabbed and post-back pagers are not).
        let Some(n) = next.captures(&content).map(|c| url_join(&final_url, &html_unescape(&c[1]))) else { break };
        if seen_pages.contains(&n) {
            break;
        }
        seen_pages.push(n.clone());
        content = match http.get_text(&n, &[]).await {
            Ok((_, p)) => p,
            Err(_) => break,
        };
    }
    Ok(Extracted::Playlist(Playlist {
        id: id.to_string(),
        title: title.unwrap_or_else(|| id.to_string()),
        extractor: "polskieradio:category".into(),
        webpage_url: url.into(),
        uploader: None,
        entries,
    }))
}

/// (name, streamName, id) of the station whose player slug is `slug`, from the player's script.
fn channel_from_bundle(js: &str, slug: &str) -> Option<(String, String, String)> {
    let re = crate::extract::util::regex_cached(r#"\{name:"([^"]*)",streamName:"([^"]*)"[^{}]*?\bid:(\d+)[^{}]*?\burl:"([^"]*)""#).ok()?;
    let found = re.captures_iter(js).find(|c| &c[4] == slug).map(|c| (c[1].to_string(), c[2].to_string(), c[3].to_string()));
    found
}

async fn player(http: &Http, url: &str, slug: &str) -> Result<Extracted> {
    let (_, page) = http.get_text(url, &[]).await?;
    let bundle = search(&page, &[r#"src="(/main\.bundle\.js[^"]*)""#]).unwrap_or_else(|| "/main.bundle.js".into());
    let (_, js) = http.get_text(&url_join("https://player.polskieradio.pl/", &bundle), &[]).await?;
    let (name, stream_name, id) = channel_from_bundle(&js, slug).ok_or_else(|| ExtractError::unavailable("Polskie Radio: no such station"))?;
    let stations = http
        .get_json("https://apipr.polskieradio.pl/api/stacje", &[("Accept", "application/json"), ("Referer", url), ("Origin", "https://player.polskieradio.pl")])
        .await?;
    let want = if stream_name.is_empty() { &name } else { &stream_name };
    let st = stations
        .as_array()
        .into_iter()
        .flatten()
        .find(|s| jstr(s, &["Name"]).as_deref() == Some(want.as_str()))
        .ok_or_else(|| ExtractError::unavailable("Polskie Radio: the station has no stream listed"))?;
    let mut formats = Vec::new();
    for s in st["Streams"].as_array().into_iter().flatten().filter_map(|s| s.as_str()) {
        let u = abs_url(s);
        if u.ends_with("/playlist.m3u8") {
            formats.push(Format::hls("hls", &u));
        } else if u.ends_with("/manifest.f4m") || u.ends_with("/Manifest") {
            continue;
        } else {
            let mut f = Format::http("icecast", &u, "mp3").audio_only("mp3");
            f.preference = Some(-1);
            formats.push(f);
        }
    }
    super::common::unique_ids(&mut formats);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Polskie Radio: no playable stream for this station"));
    }
    Ok(Extracted::Video(Media {
        id,
        title: if name.is_empty() { stream_name } else { name },
        extractor: "polskieradio:player".into(),
        webpage_url: url.into(),
        thumbnail: Some(format!("https://player.polskieradio.pl/images/{slug}-color-logo.png")),
        is_live: Some(true),
        formats,
        ..Default::default()
    }))
}

fn podcast_episode(d: &Value) -> Option<Media> {
    let id = jstr(d, &["guid"])?;
    let mut f = Format::http("http", &jstr(d, &["url"])?, "mp3").audio_only("mp3");
    f.filesize = jnum(d, &["fileSize"]).map(|n| n as u64);
    let ts = jstr(d, &["publishDate"]).and_then(|s| unix_from_iso(&s));
    Some(Media {
        title: jstr(d, &["title"]).unwrap_or_else(|| id.clone()),
        webpage_url: format!("https://podcasty.polskieradio.pl/track/{id}"),
        id,
        extractor: "polskieradio:podcast".into(),
        description: jstr(d, &["description"]).and_then(|s| clean(&s)),
        duration: jnum(d, &["length"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnail: jstr(d, &["image"]).filter(|u| u.starts_with("http")),
        channel: jstr(d, &["podcastTitle"]),
        formats: vec![f],
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (page_url, item) = split_item(url);
    match kind(&page_url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Legacy(id) => legacy(http, &page_url, &id, item).await,
        Kind::Article(_) => article(http, &page_url, item).await,
        Kind::Audition(id) => audition(http, &page_url, &id, item).await,
        Kind::Category(id) => category(http, &page_url, &id, item).await,
        Kind::Player(slug) => player(http, &page_url, &slug).await,
        Kind::PodcastList(id) => {
            let mut entries = Vec::new();
            let mut head = Value::Null;
            for page in 1..=500 {
                let d = http.get_json(&format!("{PODCAST_API}/Podcasts/{id}/?pageSize=50&page={page}"), &[]).await?;
                let items = d["items"].as_array().cloned().unwrap_or_default();
                if page == 1 {
                    head = d.clone();
                }
                for it in &items {
                    let Some(g) = jstr(it, &["guid"]) else { continue };
                    entries.push(Entry {
                        url: format!("https://podcasty.polskieradio.pl/track/{g}"),
                        id: Some(g),
                        title: jstr(it, &["title"]),
                        duration: jnum(it, &["length"]),
                        uploader: None,
                    });
                }
                let total = jnum(&head, &["itemCount"]).unwrap_or(0.0) as usize;
                if items.is_empty() || entries.len() >= total {
                    break;
                }
            }
            Ok(Extracted::Playlist(Playlist {
                id: jstr(&head, &["id"]).unwrap_or(id.clone()),
                title: jstr(&head, &["title"]).unwrap_or(id),
                extractor: "polskieradio:podcast:list".into(),
                webpage_url: page_url,
                uploader: jstr(&head, &["announcer"]),
                entries,
            }))
        }
        Kind::Podcast(guid) => {
            let d = http.post_json(&format!("{PODCAST_API}/audio"), &json!({"guids": [guid]}), &[]).await?;
            d.as_array()
                .and_then(|a| a.first())
                .and_then(podcast_episode)
                .map(Extracted::Video)
                .ok_or_else(|| ExtractError::unavailable("Polskie Radio: podcast episode not found"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(kind("https://www.polskieradio.pl/8/2382/Artykul/2534482,Zagarysci-Poezja-jak-spoiwo"), Some(Kind::Legacy("2534482".into())));
        assert_eq!(kind("https://polskieradio24.pl/130/4503/Artykul/2621876,Narusza"), Some(Kind::Legacy("2621876".into())));
        assert_eq!(kind("https://jedynka.polskieradio.pl/artykul/1587943"), Some(Kind::Article("1587943".into())));
        assert_eq!(kind("https://trojka.polskieradio.pl/artykul/2589163,Czy-wciaz"), Some(Kind::Article("2589163".into())));
        assert_eq!(kind("https://radiokierowcow.pl/artykul/2694529"), Some(Kind::Article("2694529".into())));
        assert_eq!(kind("https://jedynka.polskieradio.pl/audycje/5102"), Some(Kind::Audition("5102".into())));
        assert_eq!(kind("https://trojka.polskieradio.pl/audycja/8906"), Some(Kind::Audition("8906".into())));
        assert_eq!(kind("https://www.polskieradio.pl/dwojka/audycje/droga-przez-make,2385"), Some(Kind::Audition("2385".into())));
        assert_eq!(kind("http://www.polskieradio.pl/37,RedakcjaKatolicka/4143,Kierunek-Krakow"), Some(Kind::Category("4143".into())));
        assert_eq!(kind("https://www.polskieradio.pl/8/2385"), Some(Kind::Category("2385".into())));
        assert_eq!(kind("https://www.polskieradio.pl/Krzysztof-Dziuba/Tag175458"), Some(Kind::Category("175458".into())));
        assert_eq!(kind("https://player.polskieradio.pl/anteny/trojka"), Some(Kind::Player("trojka".into())));
        assert_eq!(kind("https://podcasty.polskieradio.pl/podcast/8/"), Some(Kind::PodcastList("8".into())));
        assert_eq!(
            kind("https://podcasty.polskieradio.pl/track/6eafe403-cb8f-4756-b896-4455c3713c32"),
            Some(Kind::Podcast("6eafe403-cb8f-4756-b896-4455c3713c32".into()))
        );
        assert!(matches("https://www.polskieradio.pl/8/2382/Artykul/2534482,x#dx-item=2516679"));
        assert!(!matches("https://www.polskieradio.pl/"));
    }

    #[test]
    fn players_and_channels() {
        let html = r#"<span data-media="{&quot;id&quot;:2516679,&quot;file&quot;:&quot;//static.prsa.pl/5861f14b.mp3&quot;,&quot;provider&quot;:&quot;audio&quot;,&quot;length&quot;:1430,&quot;desc&quot;:&quot;Zagary%C5%9Bci&quot;}"></span>
<a data-media="{&quot;id&quot;:2516679,&quot;file&quot;:&quot;//static.prsa.pl/5861f14b.mp3&quot;,&quot;desc&quot;:&quot;x&quot;}">"#;
        let r = player_recs(html);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].id, "2516679");
        assert_eq!(r[0].url, "https://static.prsa.pl/5861f14b.mp3");
        assert_eq!(r[0].title.as_deref(), Some("Zagaryści"));
        assert!(r[0].audio);
        let js = r#"o=[{name:"Jedynka",streamName:"Jedynka",shortName:"jedynka",id:1,scheduleId:1,url:"jedynka",x:1},{name:"Trójka",streamName:"Trójka",shortName:"trojka",id:3,scheduleId:3,url:"trojka"}]"#;
        assert_eq!(channel_from_bundle(js, "trojka"), Some(("Trójka".into(), "Trójka".into(), "3".into())));
    }
}
