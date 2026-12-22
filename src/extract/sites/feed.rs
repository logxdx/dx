//! Podcast and media feeds: RSS 2.0 (with the iTunes, Media RSS and Podcasting 2.0 tags) and Atom. A feed is a
//! playlist of its episodes; an episode is its `<enclosure>` (or Atom `rel="enclosure"` link, or `<media:content>`)
//! with the item's title, date, duration, description and artwork. Items without media point to their `<link>`, which
//! is extracted as a page (as yt-dlp does).
//!
//! An episode's entry link is the feed link with `#dx-episode=<guid>`: resolving it reads the feed again (kept
//! parsed for the rest of the run) so every episode keeps the feed's metadata.

use crate::extract::util::{date_from_unix, enc, html_unescape, parse_duration, unix_from_iso, url_ext, url_join};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Thumbnail};
use regex::Regex;
use roxmltree::Node;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

const EPISODE: &str = "#dx-episode=";
const MEDIA_EXTS: &[&str] = &["mp3", "m4a", "aac", "ogg", "oga", "opus", "flac", "wav", "mp4", "m4v", "mov", "webm", "mkv"];

/// A feed's episode links (made by [`playlist`]).
pub fn matches(url: &str) -> bool {
    url.starts_with("http") && url.contains(EPISODE)
}

/// One `<item>` / `<entry>`.
#[derive(Debug, Clone, Default)]
pub struct Item {
    pub guid: Option<String>,
    pub title: Option<String>,
    pub link: Option<String>,
    /// The media file: (url, MIME type, length in bytes).
    pub media: Option<(String, Option<String>, Option<u64>)>,
    pub description: Option<String>,
    pub timestamp: Option<i64>,
    pub duration: Option<f64>,
    pub image: Option<String>,
    pub author: Option<String>,
    pub explicit: Option<bool>,
    pub episode: Option<u32>,
    pub season: Option<u32>,
}

impl Item {
    /// What the episode is found by again: its guid, else its media link.
    pub fn key(&self) -> Option<String> {
        self.guid.clone().or_else(|| self.media.as_ref().map(|m| m.0.clone()))
    }
}

#[derive(Debug, Clone, Default)]
pub struct Feed {
    pub title: Option<String>,
    pub link: Option<String>,
    pub author: Option<String>,
    pub description: Option<String>,
    pub image: Option<String>,
    pub explicit: Option<bool>,
    pub items: Vec<Item>,
}

impl Feed {
    /// Whether the feed carries audio or video (a podcast), not just articles.
    pub fn has_media(&self) -> bool {
        self.items.iter().any(|i| i.media.is_some())
    }
}

/// Whether `body` is an RSS, Atom or RDF document (judged by its first tags).
pub fn looks_like_feed(body: &str) -> bool {
    let head: String = body.chars().take(4000).collect();
    let head = head.trim_start_matches('\u{feff}').trim_start();
    head.starts_with('<') && (head.contains("<rss") || head.contains("<feed") || head.contains("<rdf:RDF")) && !head.contains("<html")
}

/// Whether a Content-Type is that of a feed or of XML in general.
pub fn is_feed_type(ctype: &str) -> bool {
    let c = ctype.split(';').next().unwrap_or("").trim();
    matches!(c, "application/rss+xml" | "application/atom+xml" | "application/rdf+xml" | "application/xml" | "text/xml" | "application/x-rss+xml")
}

fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).expect("valid regex"))
}

/// Feeds written by hand often use HTML entities (`&nbsp;`) or bare `&`, which XML forbids: escape those.
fn repair_entities(xml: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    re(&RE, r"&(#[0-9]+;|#[xX][0-9a-fA-F]+;|[A-Za-z][A-Za-z0-9]*;)?")
        .replace_all(xml, |c: &regex::Captures| match c.get(1).map(|m| m.as_str()) {
            Some(e) if e.starts_with('#') || matches!(e, "amp;" | "lt;" | "gt;" | "quot;" | "apos;") => c[0].to_string(),
            Some(e) => format!("&amp;{e}"),
            None => "&amp;".to_string(),
        })
        .into_owned()
}

/// Text of HTML: tags dropped, paragraphs and line breaks kept as new lines, entities decoded.
pub fn clean_html(s: &str) -> String {
    static BR: OnceLock<Regex> = OnceLock::new();
    static TAG: OnceLock<Regex> = OnceLock::new();
    static BLANK: OnceLock<Regex> = OnceLock::new();
    let s = re(&BR, r"(?i)<br\s*/?>|</p\s*>|</li\s*>|</div\s*>|</h[1-6]\s*>").replace_all(s, "\n");
    let s = re(&TAG, r"(?s)<[^>]*>").replace_all(&s, "");
    let s = html_unescape(&s).replace('\u{a0}', " ");
    let s: Vec<&str> = s.lines().map(str::trim_end).collect();
    let s = s.join("\n");
    re(&BLANK, r"\n{3,}").replace_all(s.trim(), "\n\n").into_owned()
}

/// Seconds since 1970 of an RFC 822/2822 date (`Mon, 22 Dec 2025 10:00:00 +0000`, `... GMT`, `... EST`); ISO 8601
/// is accepted too, since feeds mix them up.
pub fn unix_from_rfc2822(s: &str) -> Option<i64> {
    let s = s.trim();
    if s.chars().next()?.is_ascii_digit() && s.contains('-') && !s.contains(' ') {
        return unix_from_iso(s);
    }
    let s = s.split_once(',').map(|(_, r)| r).unwrap_or(s);
    let p: Vec<&str> = s.split_whitespace().collect();
    let (day, mon, year) = (p.first()?.parse::<u32>().ok()?, p.get(1)?, p.get(2)?);
    let months = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    let m = months.iter().position(|x| mon.to_ascii_lowercase().starts_with(x))? + 1;
    let mut year: i64 = year.parse().ok()?;
    if year < 100 {
        year += if year < 50 { 2000 } else { 1900 };
    }
    let time = p.get(3).copied().unwrap_or("00:00:00");
    let time = if time.matches(':').count() == 1 { format!("{time}:00") } else { time.to_string() };
    let zone = p.get(4).copied().unwrap_or("Z");
    let offset = match zone.to_ascii_uppercase().as_str() {
        "GMT" | "UT" | "UTC" | "Z" => "+00:00".to_string(),
        "EST" => "-05:00".into(),
        "EDT" => "-04:00".into(),
        "CST" => "-06:00".into(),
        "CDT" => "-05:00".into(),
        "MST" => "-07:00".into(),
        "MDT" => "-06:00".into(),
        "PST" => "-08:00".into(),
        "PDT" => "-07:00".into(),
        "CET" => "+01:00".into(),
        "CEST" => "+02:00".into(),
        "BST" => "+01:00".into(),
        z if (z.starts_with('+') || z.starts_with('-')) && z.len() == 5 => format!("{}:{}", &z[..3], &z[3..]),
        _ => "+00:00".into(),
    };
    unix_from_iso(&format!("{year:04}-{m:02}-{day:02}T{time}{offset}"))
}

fn ns_is(n: &Node, hint: &str) -> bool {
    match n.tag_name().namespace() {
        None => hint.is_empty(),
        Some(ns) => {
            let ns = ns.to_ascii_lowercase();
            if hint.is_empty() {
                // RSS 2.0 has no namespace; Atom and RSS 1.0 elements are their own feed's.
                ns.contains("w3.org/2005/atom") || ns.contains("purl.org/rss/1.0")
            } else {
                ns.contains(hint)
            }
        }
    }
}

const ITUNES: &str = "itunes.com";
const MEDIA: &str = "search.yahoo.com/mrss";
const PODCAST: &str = "podcastindex.org";
const CONTENT: &str = "purl.org/rss/1.0/modules/content";

fn kids<'a, 'i>(n: Node<'a, 'i>, hint: &'static str, name: &'static str) -> impl Iterator<Item = Node<'a, 'i>> {
    n.children().filter(move |c| c.is_element() && c.tag_name().name() == name && ns_is(c, hint))
}

fn kid<'a, 'i>(n: Node<'a, 'i>, hint: &'static str, name: &'static str) -> Option<Node<'a, 'i>> {
    kids(n, hint, name).next()
}

fn text_of(n: Node) -> Option<String> {
    // Text and CDATA children together.
    let t: String = n.children().filter(|c| c.is_text()).filter_map(|c| c.text()).collect();
    let t = t.trim();
    (!t.is_empty()).then(|| t.to_string())
}

fn kid_text(n: Node, hint: &'static str, name: &'static str) -> Option<String> {
    kids(n, hint, name).find_map(text_of)
}

fn explicit(v: Option<String>) -> Option<bool> {
    match v?.to_ascii_lowercase().as_str() {
        "true" | "yes" | "explicit" => Some(true),
        "false" | "no" | "clean" => Some(false),
        _ => None,
    }
}

fn is_media(url: &str, mime: Option<&str>) -> bool {
    let m = mime.unwrap_or("").to_ascii_lowercase();
    if m.starts_with("audio/") || m.starts_with("video/") {
        return true;
    }
    if m.starts_with("image/") || m.starts_with("text/") || m.contains("html") {
        return false;
    }
    url_ext(url).is_some_and(|e| MEDIA_EXTS.contains(&e.as_str()))
}

fn image_of(n: Node) -> Option<String> {
    kid(n, ITUNES, "image")
        .and_then(|i| i.attribute("href").or(i.attribute("url")).map(str::to_string))
        .or_else(|| kid(n, PODCAST, "images").and_then(|i| i.attribute("srcset")).and_then(|s| s.split(',').next()).map(|s| s.trim().split(' ').next().unwrap_or("").to_string()))
        .or_else(|| kid(n, MEDIA, "thumbnail").and_then(|t| t.attribute("url")).map(str::to_string))
        .or_else(|| kid(n, "", "image").and_then(|i| kid_text(i, "", "url")))
        .or_else(|| kid(n, MEDIA, "group").and_then(|g| kid(g, MEDIA, "thumbnail")).and_then(|t| t.attribute("url")).map(str::to_string))
        .filter(|u| u.starts_with("http"))
}

/// The best `<media:content>` of an item (directly or in a `<media:group>`): the largest audio or video one.
fn media_content(n: Node) -> Option<(String, Option<String>, Option<u64>)> {
    let mut all: Vec<Node> = kids(n, MEDIA, "content").collect();
    for g in kids(n, MEDIA, "group") {
        all.extend(kids(g, MEDIA, "content"));
    }
    all.into_iter()
        .filter_map(|c| {
            let url = c.attribute("url")?.trim().to_string();
            let mime = c.attribute("type").map(str::to_string);
            let medium = c.attribute("medium").unwrap_or("");
            let ok = matches!(medium, "audio" | "video") || is_media(&url, mime.as_deref());
            let size = c.attribute("fileSize").and_then(|s| s.parse::<u64>().ok());
            let rank = c.attribute("bitrate").and_then(|b| b.parse::<f64>().ok()).or(size.map(|s| s as f64)).unwrap_or(0.0);
            ok.then_some((rank, (url, mime, size)))
        })
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .map(|x| x.1)
}

fn rss_item(n: Node, base: &str) -> Item {
    let enclosure = kids(n, "", "enclosure").find_map(|e| {
        let url = e.attribute("url")?.trim();
        let mime = e.attribute("type").map(|t| t.trim().to_string());
        is_media(url, mime.as_deref()).then(|| (url_join(base, url), mime, e.attribute("length").and_then(|l| l.trim().parse().ok())))
    });
    let date = kid_text(n, "", "pubDate").or_else(|| kid_text(n, "purl.org/dc", "date"));
    Item {
        guid: kid_text(n, "", "guid"),
        title: kid_text(n, "", "title").or_else(|| kid_text(n, ITUNES, "title")).map(|t| html_unescape(&t)),
        link: kid_text(n, "", "link").map(|l| url_join(base, &l)),
        media: enclosure.or_else(|| media_content(n)),
        description: kid_text(n, "", "description")
            .or_else(|| kid_text(n, CONTENT, "encoded"))
            .or_else(|| kid_text(n, ITUNES, "summary"))
            .or_else(|| kid(n, MEDIA, "group").and_then(|g| kid_text(g, MEDIA, "description")))
            .map(|d| clean_html(&d))
            .filter(|d| !d.is_empty()),
        timestamp: date.and_then(|d| unix_from_rfc2822(&d)),
        duration: kid_text(n, ITUNES, "duration").and_then(|d| parse_duration(&d)).filter(|d| *d > 0.0),
        image: image_of(n),
        author: kid_text(n, ITUNES, "author").or_else(|| kid_text(n, "purl.org/dc", "creator")).or_else(|| kid_text(n, "", "author")),
        explicit: explicit(kid_text(n, ITUNES, "explicit")),
        episode: kid_text(n, ITUNES, "episode").or_else(|| kid_text(n, PODCAST, "episode")).and_then(|e| e.parse().ok()),
        season: kid_text(n, ITUNES, "season").or_else(|| kid_text(n, PODCAST, "season")).and_then(|e| e.parse().ok()),
    }
}

fn atom_link<'a, 'i>(n: Node<'a, 'i>, rel: &str) -> Option<Node<'a, 'i>> {
    kids(n, "", "link").find(|l| l.attribute("rel").unwrap_or("alternate") == rel)
}

fn atom_entry(n: Node, base: &str) -> Item {
    let enclosure = kids(n, "", "link").filter(|l| l.attribute("rel") == Some("enclosure")).find_map(|l| {
        let url = l.attribute("href")?.trim();
        let mime = l.attribute("type").map(str::to_string);
        is_media(url, mime.as_deref()).then(|| (url_join(base, url), mime, l.attribute("length").and_then(|x| x.parse().ok())))
    });
    let date = kid_text(n, "", "published").or_else(|| kid_text(n, "", "updated"));
    Item {
        guid: kid_text(n, "", "id"),
        title: kid_text(n, "", "title").map(|t| html_unescape(&t)),
        link: atom_link(n, "alternate").and_then(|l| l.attribute("href")).map(|h| url_join(base, h)),
        media: enclosure.or_else(|| media_content(n)),
        description: kid_text(n, "", "summary")
            .or_else(|| kid_text(n, "", "content"))
            .or_else(|| kid(n, MEDIA, "group").and_then(|g| kid_text(g, MEDIA, "description")))
            .map(|d| clean_html(&d))
            .filter(|d| !d.is_empty()),
        timestamp: date.and_then(|d| unix_from_iso(&d)),
        duration: kid_text(n, ITUNES, "duration").and_then(|d| parse_duration(&d)).filter(|d| *d > 0.0),
        image: image_of(n),
        author: kid(n, "", "author").and_then(|a| kid_text(a, "", "name")),
        explicit: explicit(kid_text(n, ITUNES, "explicit")),
        episode: kid_text(n, ITUNES, "episode").and_then(|e| e.parse().ok()),
        season: kid_text(n, ITUNES, "season").and_then(|e| e.parse().ok()),
    }
}

/// Reads an RSS 2.0, RSS 1.0 (RDF) or Atom document; None when `xml` is not one.
pub fn parse(feed_url: &str, xml: &str) -> Option<Feed> {
    let xml = xml.trim_start_matches('\u{feff}');
    let opts = roxmltree::ParsingOptions { allow_dtd: true, ..Default::default() };
    let repaired;
    let doc = match roxmltree::Document::parse_with_options(xml, opts) {
        Ok(d) => d,
        Err(_) => {
            repaired = repair_entities(xml);
            let opts = roxmltree::ParsingOptions { allow_dtd: true, ..Default::default() };
            roxmltree::Document::parse_with_options(&repaired, opts).ok()?
        }
    };
    let root = doc.root_element();
    match root.tag_name().name() {
        "rss" | "RDF" => {
            let ch = kid(root, "", "channel")?;
            // RSS 1.0 keeps its items beside the channel, not in it.
            let items: Vec<Node> = if root.tag_name().name() == "RDF" { kids(root, "", "item").collect() } else { kids(ch, "", "item").collect() };
            Some(Feed {
                title: kid_text(ch, "", "title").or_else(|| kid_text(ch, ITUNES, "title")).map(|t| html_unescape(&t)),
                link: kids(ch, "", "link").find_map(text_of),
                author: kid_text(ch, ITUNES, "author").or_else(|| kid(ch, ITUNES, "owner").and_then(|o| kid_text(o, ITUNES, "name"))),
                description: kid_text(ch, "", "description").or_else(|| kid_text(ch, ITUNES, "summary")).map(|d| clean_html(&d)).filter(|d| !d.is_empty()),
                image: image_of(ch),
                explicit: explicit(kid_text(ch, ITUNES, "explicit")),
                items: items.into_iter().map(|i| rss_item(i, feed_url)).collect(),
            })
        }
        "feed" => Some(Feed {
            title: kid_text(root, "", "title").map(|t| html_unescape(&t)),
            link: atom_link(root, "alternate").and_then(|l| l.attribute("href")).map(|h| url_join(feed_url, h)),
            author: kid(root, "", "author").and_then(|a| kid_text(a, "", "name")),
            description: kid_text(root, "", "subtitle").map(|d| clean_html(&d)).filter(|d| !d.is_empty()),
            image: image_of(root).or_else(|| kid_text(root, "", "logo")).or_else(|| kid_text(root, "", "icon")),
            explicit: explicit(kid_text(root, ITUNES, "explicit")),
            items: kids(root, "", "entry").map(|e| atom_entry(e, feed_url)).collect(),
        }),
        _ => None,
    }
}

fn bare(feed_url: &str) -> &str {
    feed_url.split('#').next().unwrap_or(feed_url)
}

/// The link that resolves to episode `key` of the feed at `feed_url`.
pub fn episode_url(feed_url: &str, key: &str) -> String {
    format!("{}{EPISODE}{}", bare(feed_url), enc(key))
}

fn acodec_of(ext: &str) -> Option<&'static str> {
    Some(match ext {
        "mp3" => "mp3",
        "m4a" | "aac" => "aac",
        "opus" => "opus",
        "flac" => "flac",
        "ogg" | "oga" => "vorbis",
        _ => return None,
    })
}

/// An episode id for file names: a guid as written, but a guid that is a link (`https://host/episode/123`,
/// `https://blog/?p=12`) by its last path segment (extension dropped) or its query.
fn short_id(guid: &str) -> String {
    if !(guid.starts_with("http://") || guid.starts_with("https://")) {
        return guid.to_string();
    }
    let Ok(u) = url::Url::parse(guid) else { return guid.to_string() };
    let last = u.path_segments().and_then(|mut s| s.rfind(|x| !x.is_empty())).unwrap_or("");
    let last = last.rsplit_once('.').map(|(s, _)| s).unwrap_or(last);
    if last.len() >= 3 {
        last.to_string()
    } else if let Some(q) = u.query().filter(|q| !q.is_empty()) {
        q.to_string()
    } else {
        guid.to_string()
    }
}

/// The episode `item` of `feed` as a media item.
pub fn media(feed_url: &str, feed: &Feed, item: &Item, extractor: &str) -> Option<Media> {
    let (url, mime, len) = item.media.clone()?;
    let ext = url_ext(&url)
        .filter(|e| MEDIA_EXTS.contains(&e.as_str()))
        .or_else(|| mime.as_deref().and_then(crate::extract::util::mime_ext).map(str::to_string))
        .unwrap_or_else(|| "mp3".into());
    let audio = mime.as_deref().map_or(!matches!(ext.as_str(), "mp4" | "m4v" | "mov" | "webm" | "mkv"), |m| m.starts_with("audio/"));
    let mut f = Format::http(&ext, &url, &ext);
    if audio {
        f.vcodec = Some("none".into());
        f.acodec = acodec_of(&ext).map(str::to_string);
    }
    // Feeds often write 0 or a placeholder for the length, and ad insertion changes it.
    f.filesize_approx = len.filter(|l| *l > 10_000);
    let thumb = item.image.clone().or_else(|| feed.image.clone());
    let id = item.guid.as_deref().map(short_id).unwrap_or_else(|| short_id(&url));
    let explicit = item.explicit.or(feed.explicit);
    Some(Media {
        id,
        title: item.title.clone().unwrap_or_else(|| "episode".into()),
        extractor: extractor.into(),
        webpage_url: item.link.clone().filter(|l| l.starts_with("http")).unwrap_or_else(|| episode_url(feed_url, &item.key().unwrap_or_default())),
        uploader: item.author.clone().or_else(|| feed.author.clone()).or_else(|| feed.title.clone()),
        channel: feed.title.clone(),
        timestamp: item.timestamp,
        upload_date: item.timestamp.map(date_from_unix),
        duration: item.duration,
        description: item.description.clone(),
        thumbnail: thumb.clone(),
        thumbnails: thumb.map(|url| vec![Thumbnail { url, width: None, height: None }]).unwrap_or_default(),
        age_limit: explicit.map(|e| if e { 18 } else { 0 }),
        formats: vec![f],
        ..Default::default()
    })
}

/// The feed as a playlist: episodes link back into the feed, items without media to their page.
pub fn playlist(feed_url: &str, feed: &Feed, extractor: &str) -> Playlist {
    let entries = feed
        .items
        .iter()
        .filter_map(|i| {
            let url = match (&i.media, i.key()) {
                (Some(_), Some(k)) => episode_url(feed_url, &k),
                _ => i.link.clone().filter(|l| l.starts_with("http"))?,
            };
            Some(Entry { url, id: i.guid.as_deref().map(short_id), title: i.title.clone(), duration: i.duration, uploader: i.author.clone() })
        })
        .collect();
    Playlist {
        id: bare(feed_url).to_string(),
        title: feed.title.clone().unwrap_or_else(|| bare(feed_url).to_string()),
        extractor: extractor.into(),
        webpage_url: bare(feed_url).to_string(),
        uploader: feed.author.clone(),
        entries,
    }
}

fn cache() -> &'static Mutex<HashMap<String, Arc<Feed>>> {
    static C: OnceLock<Mutex<HashMap<String, Arc<Feed>>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Keeps a parsed feed for the episodes of it resolved later in the run.
pub fn remember(feed_url: &str, feed: Feed) -> Arc<Feed> {
    let f = Arc::new(feed);
    cache().lock().unwrap().insert(bare(feed_url).to_string(), f.clone());
    f
}

/// The feed at `feed_url`, fetched once per run.
pub async fn fetch(http: &Http, feed_url: &str) -> Result<Arc<Feed>> {
    if let Some(f) = cache().lock().unwrap().get(bare(feed_url)).cloned() {
        return Ok(f);
    }
    let (_, body) = http.get_text(bare(feed_url), &[("Accept", "application/rss+xml, application/atom+xml, application/xml;q=0.9, */*;q=0.8")]).await?;
    let feed = parse(feed_url, &body).ok_or_else(|| ExtractError::parse(format!("{feed_url} is not an RSS or Atom feed")))?;
    Ok(remember(feed_url, feed))
}

/// A whole feed as a playlist (for sites whose shows are a feed).
pub async fn extract_feed(http: &Http, feed_url: &str, extractor: &str) -> Result<Extracted> {
    let feed = fetch(http, feed_url).await?;
    Ok(Extracted::Playlist(playlist(feed_url, &feed, extractor)))
}

/// A fetched document that is a feed: the playlist of its items.
pub fn from_text(feed_url: &str, body: &str) -> Option<Extracted> {
    let feed = parse(feed_url, body)?;
    if feed.items.is_empty() && feed.title.is_none() {
        return None;
    }
    let feed = remember(feed_url, feed);
    Some(Extracted::Playlist(playlist(feed_url, &feed, "rss")))
}

/// The episode of `feed` whose guid (or media link) is `key`.
pub fn find<'a>(feed: &'a Feed, key: &str) -> Option<&'a Item> {
    feed.items.iter().find(|i| i.guid.as_deref() == Some(key)).or_else(|| feed.items.iter().find(|i| i.media.as_ref().is_some_and(|m| m.0 == key)))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (feed_url, key) = url.split_once(EPISODE).ok_or_else(|| ExtractError::unsupported(url))?;
    let key = url::form_urlencoded::parse(format!("k={key}").as_bytes()).next().map(|(_, v)| v.into_owned()).unwrap_or_default();
    let feed = fetch(http, feed_url).await?;
    let item = find(&feed, &key).ok_or_else(|| ExtractError::unavailable(format!("episode {key} is no longer in the feed {feed_url}")))?;
    media(feed_url, &feed, item, "rss").map(Extracted::Video).ok_or_else(|| ExtractError::unavailable("this feed item has no media"))
}

/// The same page, however written (scheme, `www.`, trailing slash).
pub fn same_page(a: &str, b: &str) -> bool {
    let norm = |u: &str| -> String {
        let u = u.split('#').next().unwrap_or(u);
        let u = u.trim_start_matches("https://").trim_start_matches("http://").trim_start_matches("www.");
        u.trim_end_matches('/').to_ascii_lowercase()
    };
    !a.is_empty() && norm(a) == norm(b)
}

/// The feeds a page names in `<link rel="alternate" type="application/rss+xml|atom+xml" href=...>`.
pub fn alternate_feeds(page_url: &str, html: &str) -> Vec<String> {
    static LINK: OnceLock<Regex> = OnceLock::new();
    static HREF: OnceLock<Regex> = OnceLock::new();
    let link = re(&LINK, r#"(?is)<link\b[^>]*\btype\s*=\s*["']application/(?:rss|atom)\+xml["'][^>]*>"#);
    let href = re(&HREF, r#"(?is)\bhref\s*=\s*["']([^"']+)["']"#);
    let mut out: Vec<String> = Vec::new();
    for tag in link.find_iter(html) {
        let t = tag.as_str().to_ascii_lowercase();
        if !t.contains("alternate") {
            continue;
        }
        if let Some(h) = href.captures(tag.as_str()) {
            let u = url_join(page_url, &h[1]);
            // A blog's comment feeds are never a podcast.
            if u.starts_with("http") && !u.contains("/comments/feed") && !out.contains(&u) {
                out.push(u);
            }
        }
    }
    out
}

/// A page that is a podcast's (its home page names the feed, or an episode page is an item's link): the feed, or
/// that episode. Feeds without audio or video (a blog's posts) are ignored.
pub async fn from_page(http: &Http, page_url: &str, html: &str) -> Option<Extracted> {
    for feed_url in alternate_feeds(page_url, html).into_iter().take(3) {
        let Ok(feed) = fetch(http, &feed_url).await else { continue };
        if !feed.has_media() {
            continue;
        }
        if let Some(item) = feed.items.iter().find(|i| i.link.as_deref().is_some_and(|l| same_page(l, page_url))) {
            if let Some(m) = media(&feed_url, &feed, item, "rss") {
                return Some(Extracted::Video(m));
            }
        }
        let root = url::Url::parse(page_url).map(|u| u.path().trim_matches('/').is_empty()).unwrap_or(false);
        if root || feed.link.as_deref().is_some_and(|l| same_page(l, page_url)) {
            return Some(Extracted::Playlist(playlist(&feed_url, &feed, "rss")));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const RSS: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:itunes="http://www.itunes.com/dtds/podcast-1.0.dtd" xmlns:content="http://purl.org/rss/1.0/modules/content/" xmlns:podcast="https://podcastindex.org/namespace/1.0">
<channel>
  <title>The Show</title>
  <link>https://show.example/</link>
  <description><![CDATA[<p>A show about <b>things</b>.</p>]]></description>
  <itunes:author>Ann Host</itunes:author>
  <itunes:image href="https://cdn.example/show.jpg"/>
  <itunes:explicit>false</itunes:explicit>
  <item>
    <title>Ep 2: Second &amp; last</title>
    <link>https://show.example/ep2</link>
    <guid isPermaLink="false">abc-2</guid>
    <pubDate>Tue, 03 Dec 2024 08:30:00 -0500</pubDate>
    <enclosure url="https://cdn.example/ep2.mp3?src=rss" length="12345678" type="audio/mpeg"/>
    <itunes:duration>1:02:03</itunes:duration>
    <itunes:episode>2</itunes:episode>
    <itunes:explicit>yes</itunes:explicit>
    <content:encoded><![CDATA[<p>Line one</p><p>Line&nbsp;two</p>]]></content:encoded>
  </item>
  <item>
    <title>Ep 1</title>
    <guid>https://show.example/?p=1</guid>
    <pubDate>Mon, 2 Dec 2024 10:00 GMT</pubDate>
    <enclosure url="https://cdn.example/ep1" length="0" type="video/mp4"/>
    <itunes:duration>754</itunes:duration>
    <itunes:image href="https://cdn.example/ep1.jpg"/>
  </item>
  <item>
    <title>Show notes post</title>
    <link>https://show.example/notes</link>
    <enclosure url="https://cdn.example/cover.jpg" type="image/jpeg" length="100"/>
  </item>
</channel>
</rss>"#;

    #[test]
    fn reads_a_podcast_feed() {
        let feed = parse("https://feeds.example/show.xml", RSS).unwrap();
        assert_eq!(feed.title.as_deref(), Some("The Show"));
        assert_eq!(feed.description.as_deref(), Some("A show about things."));
        assert_eq!(feed.items.len(), 3);
        assert!(feed.has_media());
        let pl = playlist("https://feeds.example/show.xml", &feed, "rss");
        assert_eq!(pl.title, "The Show");
        assert_eq!(pl.entries.len(), 3);
        assert_eq!(pl.entries[0].url, "https://feeds.example/show.xml#dx-episode=abc-2");
        assert_eq!(pl.entries[1].url, "https://feeds.example/show.xml#dx-episode=https%3A%2F%2Fshow.example%2F%3Fp%3D1");
        // An item whose enclosure is an image is a page, not an episode.
        assert_eq!(pl.entries[2].url, "https://show.example/notes");

        let m = media("https://feeds.example/show.xml", &feed, &feed.items[0], "rss").unwrap();
        assert_eq!(m.id, "abc-2");
        assert_eq!(m.title, "Ep 2: Second & last");
        assert_eq!(m.webpage_url, "https://show.example/ep2");
        assert_eq!(m.duration, Some(3723.0));
        assert_eq!(m.timestamp, Some(1733232600));
        assert_eq!(m.upload_date.as_deref(), Some("20241203"));
        assert_eq!(m.description.as_deref(), Some("Line one\nLine two"));
        assert_eq!(m.thumbnail.as_deref(), Some("https://cdn.example/show.jpg"));
        assert_eq!(m.uploader.as_deref(), Some("Ann Host"));
        assert_eq!(m.channel.as_deref(), Some("The Show"));
        assert_eq!(m.age_limit, Some(18));
        let f = &m.formats[0];
        assert_eq!((f.ext.as_str(), f.url.as_str(), f.filesize_approx), ("mp3", "https://cdn.example/ep2.mp3?src=rss", Some(12345678)));
        assert!(f.is_audio_only());

        let m = media("https://feeds.example/show.xml", &feed, &feed.items[1], "rss").unwrap();
        assert_eq!(m.timestamp, Some(1733133600));
        assert_eq!(m.duration, Some(754.0));
        assert_eq!(m.thumbnail.as_deref(), Some("https://cdn.example/ep1.jpg"));
        assert_eq!(m.age_limit, Some(0));
        assert_eq!(m.formats[0].ext, "mp4");
        assert_eq!(m.formats[0].filesize_approx, None);
        assert!(m.formats[0].has_video());
        assert!(find(&feed, "https://show.example/?p=1").is_some());
        assert_eq!(m.id, "p=1");
        assert_eq!(short_id("https://api.spreaker.com/episode/77176353"), "77176353");
        assert_eq!(short_id("tag:x,2024:ep-1"), "tag:x,2024:ep-1");
    }

    #[test]
    fn reads_atom_and_broken_feeds() {
        let atom = r#"<feed xmlns="http://www.w3.org/2005/Atom" xmlns:media="http://search.yahoo.com/mrss/">
          <title>Channel</title><link rel="alternate" href="https://v.example/c"/>
          <entry><id>yt:video:x1</id><title>Vid</title><link rel="alternate" href="https://www.youtube.com/watch?v=x1"/>
            <published>2024-01-02T03:04:05+00:00</published>
            <media:group><media:thumbnail url="https://i.example/x1.jpg"/><media:description>Desc</media:description></media:group></entry>
          <entry><id>e2</id><title>Pod</title><link rel="enclosure" href="/a/e2.m4a" type="audio/x-m4a" length="999999"/></entry>
        </feed>"#;
        let feed = parse("https://v.example/feed.atom", atom).unwrap();
        assert_eq!(feed.link.as_deref(), Some("https://v.example/c"));
        let pl = playlist("https://v.example/feed.atom", &feed, "rss");
        assert_eq!(pl.entries[0].url, "https://www.youtube.com/watch?v=x1");
        assert_eq!(pl.entries[1].url, "https://v.example/feed.atom#dx-episode=e2");
        let m = media("https://v.example/feed.atom", &feed, &feed.items[1], "rss").unwrap();
        assert_eq!(m.formats[0].url, "https://v.example/a/e2.m4a");
        assert_eq!(m.formats[0].ext, "m4a");
        assert_eq!(feed.items[0].description.as_deref(), Some("Desc"));
        assert_eq!(feed.items[0].timestamp, Some(1704164645));

        // HTML entities and a bare `&` are not XML; such feeds still read.
        let broken = r#"<rss><channel><title>Tom &amp; Jerry&nbsp;Show & Co</title>
            <item><title>Caf&eacute;</title><enclosure url="https://c.example/1.mp3?a=1&b=2" type="audio/mpeg"/></item></channel></rss>"#;
        let feed = parse("https://c.example/rss", broken).unwrap();
        assert_eq!(feed.title.as_deref(), Some("Tom & Jerry\u{a0}Show & Co"));
        assert_eq!(feed.items[0].media.as_ref().unwrap().0, "https://c.example/1.mp3?a=1&b=2");
        assert!(parse("https://x", "<html><body>hi</body></html>").is_none());
        assert!(looks_like_feed("\u{feff}<?xml version=\"1.0\"?>\n<rss version=\"2.0\">"));
        assert!(!looks_like_feed("<!doctype html><html><link type=\"application/rss+xml\">"));
    }

    #[test]
    fn dates_and_page_links() {
        assert_eq!(unix_from_rfc2822("Thu, 01 Jan 1970 00:00:00 GMT"), Some(0));
        assert_eq!(unix_from_rfc2822("Wed, 4 Sep 2024 13:00:00 EDT"), Some(1725469200));
        assert_eq!(unix_from_rfc2822("4 Sep 2024 17:00 +0000"), Some(1725469200));
        assert_eq!(unix_from_rfc2822("2024-09-04T17:00:00Z"), Some(1725469200));
        assert!(same_page("http://www.show.example/ep2/", "https://show.example/ep2"));
        let html = r#"<link rel="alternate" type="application/rss+xml" title="Feed" href="/feed/">
            <link rel="alternate" type="application/rss+xml" href="https://b.example/post/comments/feed/">
            <link type="application/atom+xml" rel="alternate" href="https://b.example/atom.xml">"#;
        assert_eq!(alternate_feeds("https://b.example/post", html), vec!["https://b.example/feed/", "https://b.example/atom.xml"]);
        assert_eq!(clean_html("<p>a<br/>b</p>\n\n\n\n<p>c &amp; d</p>"), "a\nb\n\nc & d");
    }
}
