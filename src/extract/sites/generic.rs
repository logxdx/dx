//! Any other page: a direct media link, or an HTML page. A page is read the way yt-dlp's generic extractor reads it:
//!
//! 1. Players of sites dx has an extractor for (YouTube, Vimeo, JW Player, Brightcove, Wistia, Kaltura, PeerTube,
//!    ...) embedded as iframes, script markers or meta tags are handed to that extractor; several make a playlist.
//! 2. Otherwise the page's own media: JSON-LD `VideoObject`/`AudioObject`, `og:video`/`og:audio`,
//!    `twitter:player:stream`, `<video>`/`<audio>`/`<source>` tags, and HLS/DASH/media links written in its scripts.
//! 3. Otherwise its oEmbed document, and last the player page its JSON-LD `embedUrl` or `twitter:player` points to.

use crate::extract::util::{self, enc, html_title, html_unescape, json_ld, jstr, meta, query_param, url_ext, url_join};
use crate::extract::{ExtractError, Extracted, Entry, Format, Http, Media, Playlist, Protocol, Result, Subtitle, Thumbnail};
use regex::Regex;
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::sync::OnceLock;

const MEDIA_EXTS: &[&str] = &["mp4", "m4v", "webm", "mkv", "mov", "flv", "ogv", "mp3", "m4a", "aac", "ogg", "opus", "flac", "wav", "ts"];

fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).expect("valid regex"))
}

fn protocol_of(url: &str, mime: Option<&str>) -> Option<Protocol> {
    let ext = url_ext(url);
    let mime = mime.unwrap_or("");
    if ext.as_deref() == Some("m3u8") || mime.contains("mpegurl") {
        return Some(Protocol::M3u8);
    }
    if ext.as_deref() == Some("mpd") || mime.contains("dash+xml") {
        return Some(Protocol::Dash);
    }
    if mime.starts_with("video/") || mime.starts_with("audio/") || ext.as_deref().is_some_and(|e| MEDIA_EXTS.contains(&e)) {
        return Some(Protocol::Https);
    }
    None
}

fn format_for(url: &str, mime: Option<&str>, id: String) -> Option<Format> {
    let protocol = protocol_of(url, mime)?;
    let ext = match protocol {
        Protocol::M3u8 | Protocol::Dash => "mp4".to_string(),
        Protocol::Https => url_ext(url)
            .filter(|e| MEDIA_EXTS.contains(&e.as_str()))
            .or_else(|| mime.and_then(util::mime_ext).map(str::to_string))
            .unwrap_or_else(|| "mp4".into()),
    };
    let audio_only = matches!(ext.as_str(), "mp3" | "m4a" | "aac" | "ogg" | "opus" | "flac" | "wav")
        || mime.is_some_and(|m| m.starts_with("audio/"));
    let (mut vcodec, acodec) = mime.map(util::codecs_from_mime).unwrap_or((None, None));
    if audio_only {
        vcodec = Some("none".into());
    }
    Some(Format { format_id: id, url: url.to_string(), ext, protocol, vcodec, acodec, ..Default::default() })
}

/// The link a dedicated extractor takes for an embedded player at `raw` (an iframe `src`, a meta tag), if any.
pub fn embed_target(page_url: &str, raw: &str) -> Option<String> {
    let raw = raw.trim().replace("\\/", "/");
    if raw.is_empty() || raw.starts_with("about:") || raw.starts_with("javascript:") || raw.starts_with("data:") {
        return None;
    }
    let u = url_join(page_url, &raw);
    if !u.starts_with("http") {
        return None;
    }
    let h = util::host(&u);
    // Players whose embed link is not the link their extractor takes.
    if h == "w.soundcloud.com" {
        return query_param(&u, "url").filter(|x| super::soundcloud::matches(x));
    }
    if h.ends_with("facebook.com") && u.contains("/plugins/video.php") {
        return query_param(&u, "href").filter(|x| super::facebook::matches(x));
    }
    if super::youtube::matches(&u) {
        if let Some(id) = super::youtube::video_id(&u) {
            return Some(format!("https://www.youtube.com/watch?v={id}"));
        }
        return query_param(&u, "list")
            .filter(|l| l.len() > 10 && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'))
            .map(|l| format!("https://www.youtube.com/playlist?list={l}"));
    }
    if u.split('#').next() == page_url.split('#').next() {
        return None;
    }
    super::claims(&u).then_some(u)
}

/// Embed codes that are not iframes: script players identified by a media id in the page.
fn marker_embeds(html: &str, out: &mut Vec<String>) {
    static WISTIA: OnceLock<Regex> = OnceLock::new();
    static JW: OnceLock<Regex> = OnceLock::new();
    static TG: OnceLock<Regex> = OnceLock::new();
    static KWIDGET: OnceLock<Regex> = OnceLock::new();
    static VIDYARD: OnceLock<Regex> = OnceLock::new();
    static BC_TAG: OnceLock<Regex> = OnceLock::new();
    static BC_SCRIPT: OnceLock<Regex> = OnceLock::new();
    static ATTR: OnceLock<Regex> = OnceLock::new();
    let attr_re = re(&ATTR, r#"(?is)\b(data-[a-z-]+)\s*=\s*["']([^"']*)["']"#);
    let attrs = |tag: &str| -> BTreeMap<String, String> {
        attr_re.captures_iter(tag).map(|c| (c[1].to_ascii_lowercase(), html_unescape(&c[2]))).collect()
    };

    for c in re(&WISTIA, r#"(?:wistia_async_|data-wistia-?id=["']|Wistia\.embed\(["']|wistia\.(?:com|net)/embed/medias/)([a-z0-9]{10})\b"#)
        .captures_iter(html)
    {
        out.push(format!("https://fast.wistia.net/embed/iframe/{}", &c[1]));
    }
    for c in re(
        &JW,
        r#"(?:(?:content\.jwplatform|cdn\.jwplayer)\.com/(?:players/([A-Za-z0-9]{8})-[A-Za-z0-9]{8}|(?:v2/media|manifests|previews)/([A-Za-z0-9]{8})\b)|\bbotr_([A-Za-z0-9]{8})_[A-Za-z0-9]{8}_div)"#,
    )
    .captures_iter(html)
    {
        if let Some(id) = c.get(1).or(c.get(2)).or(c.get(3)) {
            out.push(format!("https://cdn.jwplayer.com/v2/media/{}", id.as_str()));
        }
    }
    for c in re(&TG, r#"data-telegram-post\s*=\s*["']([A-Za-z0-9_]{4,}/\d+)["']"#).captures_iter(html) {
        out.push(format!("https://t.me/{}", &c[1]));
    }
    for c in re(
        &KWIDGET,
        r#"(?s)kWidget\.(?:thumb)?[Ee]mbed\(\s*\{.{0,3000}?["']?wid["']?\s*:\s*["']_?(\d+)["'].{0,3000}?["']?entry_?[Ii]d["']?\s*:\s*["']([0-9a-z_]+)["']"#,
    )
    .captures_iter(html)
    {
        out.push(super::kaltura::canonical(&c[1], &c[2]));
    }
    // Kaltura MediaSpace pages: the entry's thumbnail (og:image) or a playManifest link names partner and entry.
    static KTHUMB: OnceLock<Regex> = OnceLock::new();
    let kre = re(&KTHUMB, r#"kaltura\.com/p/(\d+)/sp/\d+/(thumbnail|playManifest)/entry_?[iI]d/([0-9a-z_]{8,})"#);
    let og_image = meta(html, &["og:image", "og:image:secure_url"]).unwrap_or_default();
    for c in kre.captures_iter(&og_image).chain(kre.captures_iter(html).filter(|c| &c[2] == "playManifest")) {
        out.push(super::kaltura::canonical(&c[1], &c[3]));
    }
    for m in re(&VIDYARD, r#"(?is)<(?:img|div|script)\b[^>]*vidyard[^>]*>"#).find_iter(html) {
        if let Some(uuid) = attrs(m.as_str()).get("data-uuid").filter(|u| u.len() >= 16) {
            out.push(format!("https://play.vidyard.com/{uuid}"));
        }
    }
    // Brightcove's in-page player: `<video-js data-account=... data-player=... data-video-id=...>`.
    if html.contains("brightcove") {
        let script = re(&BC_SCRIPT, r#"players\.brightcove\.net/(\d+)/([^/"'_]+)_([^/"']+)/index(?:\.min)?\.js"#).captures(html);
        for m in re(&BC_TAG, r#"(?is)<video(?:-js)?\b[^>]*\bdata-video-id\s*=[^>]*>"#).find_iter(html) {
            let a = attrs(m.as_str());
            let Some(vid) = a.get("data-video-id").filter(|v| !v.is_empty()) else { continue };
            let account = a.get("data-account").cloned().or_else(|| script.as_ref().map(|s| s[1].to_string()));
            let Some(account) = account.filter(|x| x.chars().all(|c| c.is_ascii_digit())) else { continue };
            let player = a.get("data-player").cloned().or_else(|| script.as_ref().map(|s| s[2].to_string())).unwrap_or("default".into());
            let embed = a.get("data-embed").cloned().or_else(|| script.as_ref().map(|s| s[3].to_string())).unwrap_or("default".into());
            out.push(format!("https://players.brightcove.net/{account}/{player}_{embed}/index.html?videoId={}", enc(vid)));
        }
    }
}

/// Every embedded player of a site dx has an extractor for, in page order, without repeats.
pub fn find_embeds(page_url: &str, html: &str) -> Vec<String> {
    static FRAME: OnceLock<Regex> = OnceLock::new();
    static SRC: OnceLock<Regex> = OnceLock::new();
    let frame_re = re(&FRAME, r#"(?is)<(?:iframe|embed|object)\b[^>]*>"#);
    let src_re = re(&SRC, r#"(?is)\b(?:data-(?:lazy-)?src|src|data)\s*=\s*["']([^"']+)["']"#);
    let mut raw: Vec<String> = Vec::new();
    for tag in frame_re.find_iter(html) {
        raw.extend(src_re.captures_iter(tag.as_str()).map(|c| c[1].to_string()));
    }
    for item in json_ld(html) {
        if is_media_object(&item) {
            raw.extend(jstr(&item, &["embedUrl"]));
            raw.extend(jstr(&item, &["contentUrl"]));
        }
    }
    raw.extend(meta(html, &["og:video:secure_url"]));
    raw.extend(meta(html, &["og:video:url"]));
    raw.extend(meta(html, &["og:video"]));
    raw.extend(meta(html, &["twitter:player"]));
    let mut out: Vec<String> = raw.iter().filter_map(|r| embed_target(page_url, r)).collect();
    marker_embeds(html, &mut out);
    player_marker_embeds(html, &mut out);
    let mut seen = HashSet::new();
    out.retain(|u| seen.insert(dedupe_key(u)));
    // Players that may only play on the site that embeds them get that page as their Referer.
    out.into_iter()
        .map(|u| match util::host(&u).as_str() {
            "player.vimeo.com" | "players.brightcove.net" | "fast.wistia.net" => util::smuggle_referer(&u, page_url),
            h if player_embed_wants_referer(h) => util::smuggle_referer(&u, page_url),
            _ => u,
        })
        .collect()
}

/// Two embeds of the same media compare equal (`?autoplay=1` and the like ignored).
fn dedupe_key(u: &str) -> String {
    let Ok(p) = url::Url::parse(u) else { return u.to_string() };
    let keep = ["v", "list", "h", "video", "channel", "clip", "videoId", "playlistId", "entry_id", "url", "id", "oid", "embed"];
    let q: Vec<String> = p.query_pairs().filter(|(k, _)| keep.contains(&k.as_ref())).map(|(k, v)| format!("{k}={v}")).collect();
    format!("{}{}?{}", util::host(u), p.path().trim_end_matches('/'), q.join("&"))
}

fn is_media_object(item: &Value) -> bool {
    let t = item.get("@type").map(|t| t.to_string()).unwrap_or_default();
    t.contains("VideoObject") || t.contains("AudioObject")
}

fn first_str(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Array(a) => a.iter().find_map(|x| first_str(Some(x))),
        Value::Object(o) => first_str(o.get("url").or(o.get("contentUrl")).or(o.get("name"))),
        _ => None,
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (url, _) = util::unsmuggle_referer(url);
    let url = url.as_str();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(ExtractError::unsupported(url));
    }
    // A direct media link needs no page: its type is known from the extension or the server's Content-Type.
    let (final_url, ctype, size) = http.probe(url, &[]).await?;
    if let Some(mut f) = format_for(&final_url, ctype.as_deref(), "direct".into()) {
        f.filesize = size.filter(|_| f.protocol == Protocol::Https);
        let name = final_url.rsplit('/').next().unwrap_or("media").split('?').next().unwrap_or("media").to_string();
        let title = name.rsplit_once('.').map(|(t, _)| t.to_string()).unwrap_or(name.clone());
        let title = percent_decode(&title);
        return Ok(Extracted::Video(Media {
            id: title.clone(),
            title,
            extractor: "generic".into(),
            webpage_url: url.to_string(),
            formats: vec![f],
            ..Default::default()
        }));
    }
    let ctype = ctype.unwrap_or_else(|| "text/html".into());
    // An RSS or Atom feed (a podcast): a playlist of its episodes.
    if super::feed::is_feed_type(&ctype) || ctype.starts_with("text/plain") {
        let (feed_url, body) = http.get_text(&final_url, &[]).await?;
        if super::feed::looks_like_feed(&body) {
            if let Some(found) = super::feed::from_text(&feed_url, &body) {
                return Ok(found);
            }
        }
        return Err(ExtractError::unsupported(url));
    }
    if !ctype.contains("html") {
        return Err(ExtractError::unsupported(url));
    }
    let (page_url, html) = http.get_text(&final_url, &[]).await?;
    // Some servers send feeds as text/html.
    if super::feed::looks_like_feed(&html) {
        if let Some(found) = super::feed::from_text(&page_url, &html) {
            return Ok(found);
        }
    }
    match from_html(&page_url, &html) {
        Err(e) if e.code == "UNSUPPORTED_URL" => {
            if let Some(found) = from_oembed(http, &page_url, &html).await {
                return Ok(found);
            }
            // A podcast's own page: the feed it names (its home page) or the episode of it (an episode page).
            if let Some(found) = super::feed::from_page(http, &page_url, &html).await {
                return Ok(found);
            }
            if let Some(next) = player_page(&page_url, &html) {
                return Ok(Extracted::Url { url: next });
            }
            Err(e)
        }
        // Audio files loose in a podcast's page (its episode list, or one episode): the feed the page names says
        // which episode is which, with its metadata.
        Ok(Extracted::Video(m)) if m.formats.iter().all(|f| f.is_audio_only() && f.protocol == Protocol::Https) => {
            match super::feed::from_page(http, &page_url, &html).await {
                Some(found) => Ok(found),
                None => Ok(Extracted::Video(m)),
            }
        }
        other => other,
    }
}

/// The page's oEmbed document (`<link type="application/json+oembed">`), and the players in its `html`.
async fn from_oembed(http: &Http, page_url: &str, html: &str) -> Option<Extracted> {
    static LINK: OnceLock<Regex> = OnceLock::new();
    static HREF: OnceLock<Regex> = OnceLock::new();
    let tag = re(&LINK, r#"(?is)<link\b[^>]*application/json\+oembed[^>]*>"#).find(html)?;
    let href = re(&HREF, r#"(?is)\bhref\s*=\s*["']([^"']+)["']"#).captures(tag.as_str())?;
    let doc = http.get_json(&url_join(page_url, &href[1]), &[]).await.ok()?;
    let embed_html = jstr(&doc, &["html"])?;
    let embeds = find_embeds(page_url, &embed_html);
    let title = jstr(&doc, &["title"]);
    embeds_result(page_url, title, embeds)
}

/// A player page that the page points to but that no extractor claims, to be scanned in turn.
fn player_page(page_url: &str, html: &str) -> Option<String> {
    let ld = json_ld(html);
    let ld_embed = ld.iter().filter(|i| is_media_object(i)).find_map(|i| jstr(i, &["embedUrl"]));
    let og_html = meta(html, &["og:video:type"]).filter(|t| t.contains("html")).and_then(|_| meta(html, &["og:video:url", "og:video"]));
    [ld_embed, meta(html, &["twitter:player"]), og_html]
        .into_iter()
        .flatten()
        .map(|u| url_join(page_url, &u))
        .find(|u| u.starts_with("http") && u.split('#').next() != page_url.split('#').next())
}

fn embeds_result(page_url: &str, title: Option<String>, embeds: Vec<String>) -> Option<Extracted> {
    match embeds.len() {
        0 => None,
        1 => Some(Extracted::Url { url: embeds.into_iter().next()? }),
        _ => Some(Extracted::Playlist(Playlist {
            id: page_id(page_url),
            title: title.unwrap_or_else(|| page_id(page_url)),
            extractor: "generic".into(),
            webpage_url: page_url.to_string(),
            uploader: None,
            entries: embeds.into_iter().map(|url| Entry { url, ..Default::default() }).collect(),
        })),
    }
}

fn percent_decode(s: &str) -> String {
    url::form_urlencoded::parse(format!("x={}", s.replace('+', "%2B")).as_bytes())
        .next()
        .map(|(_, v)| v.into_owned())
        .unwrap_or_else(|| s.to_string())
}

fn page_id(page_url: &str) -> String {
    let id = page_url
        .split(['?', '#'])
        .next()
        .unwrap_or(page_url)
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or("video")
        .to_string();
    let id = [".html", ".htm", ".php", ".aspx", ".asp", ".jsp", ".shtml"]
        .iter()
        .find_map(|e| id.strip_suffix(e))
        .unwrap_or(&id)
        .to_string();
    if id.is_empty() || id.contains(':') {
        util::host(page_url)
    } else {
        id
    }
}

/// Finds the media in an HTML page (separate from the fetch so it can be tested offline).
pub fn from_html(page_url: &str, html: &str) -> Result<Extracted> {
    let page_title = meta(html, &["og:title", "twitter:title"]).or_else(|| html_title(html));
    let embeds = find_embeds(page_url, html);
    if let Some(found) = embeds_result(page_url, page_title.clone(), embeds) {
        return Ok(found);
    }

    let mut found: Vec<(String, Option<String>)> = Vec::new();
    let mut push = |u: String, mime: Option<String>| {
        let u = u.replace("\\/", "/").replace("\\u0026", "&").replace("&amp;", "&");
        found.push((url_join(page_url, &u), mime));
    };

    let ld = json_ld(html);
    let ld_video: Option<&Value> = ld.iter().find(|i| is_media_object(i) && i.get("contentUrl").is_some()).or_else(|| ld.iter().find(|i| is_media_object(i)));
    for item in ld.iter().filter(|i| is_media_object(i)) {
        if let Some(c) = jstr(item, &["contentUrl"]) {
            push(c, jstr(item, &["encodingFormat"]).filter(|m| m.contains('/')));
        }
    }
    for key in ["og:video:secure_url", "og:video:url", "og:video", "twitter:player:stream", "contenturl"] {
        if let Some(v) = meta(html, &[key]) {
            let mime = meta(html, &["og:video:type", "twitter:player:stream:content_type"]);
            push(v, mime);
        }
    }
    for key in ["og:audio:secure_url", "og:audio:url", "og:audio"] {
        if let Some(v) = meta(html, &[key]) {
            let mime = meta(html, &["og:audio:type"]).or_else(|| Some("audio/mpeg".into()).filter(|_| url_ext(&v).is_none()));
            push(v, mime);
        }
    }
    static VIDEO: OnceLock<Regex> = OnceLock::new();
    static SRC: OnceLock<Regex> = OnceLock::new();
    static TYPE: OnceLock<Regex> = OnceLock::new();
    let video_re = re(&VIDEO, r#"(?is)<(?:video|audio|source)\b[^>]*>"#);
    let src_re = re(&SRC, r#"(?is)\b(?:data-)?src\s*=\s*["']([^"']+)["']"#);
    let type_re = re(&TYPE, r#"(?is)\btype\s*=\s*["']([^"']+)["']"#);
    for tag in video_re.find_iter(html) {
        if let Some(src) = src_re.captures(tag.as_str()) {
            let mime = type_re.captures(tag.as_str()).map(|c| c[1].to_string());
            if !src[1].starts_with("blob:") {
                push(src[1].to_string(), mime);
            }
        }
    }
    // Stream and media URLs written anywhere in the page (player configs, JSON blobs).
    static RAW: OnceLock<Regex> = OnceLock::new();
    // Backslashes allowed inside: JSON writes `https:\/\/cdn\/a.m3u8`, unescaped by `push`.
    let raw_re = re(&RAW, r#"https?:(?:\\?/){2}[^\s"'<>]+?\.(?:m3u8|mpd|mp4|webm|m4a|mp3)(?:\?[^\s"'<>\\]*)?(?:["'\s<>\\]|$)"#);
    for m in raw_re.find_iter(html) {
        let s = m.as_str().trim_end_matches(['"', '\'', ' ', '<', '>', '\\', '\n', '\t']);
        push(s.to_string(), None);
    }

    let mut formats = Vec::new();
    let mut seen = HashSet::new();
    let bare = |u: &str| u.split('#').next().unwrap_or(u).trim_start_matches("https:").trim_start_matches("http:").to_string();
    for (u, mime) in found {
        // An og:video that is the page itself (some CMSs declare it `video/mp4`).
        if !seen.insert(u.clone()) || bare(&u) == bare(page_url) {
            continue;
        }
        let id = format!("{}-{}", formats.len(), url_ext(&u).unwrap_or_else(|| "media".into()));
        if let Some(mut f) = format_for(&u, mime.as_deref(), id) {
            f.http_headers.insert("Referer".into(), page_url.to_string());
            // Streams are usually the full ladder; plain files found loose in a page are often previews.
            f.preference = Some(match f.protocol {
                Protocol::M3u8 | Protocol::Dash => 1,
                Protocol::Https => 0,
            });
            formats.push(f);
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unsupported(page_url));
    }

    // `<track kind="subtitles|captions" src=... srclang=...>` next to a `<video>`.
    static TRACK: OnceLock<Regex> = OnceLock::new();
    static LANG: OnceLock<Regex> = OnceLock::new();
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for tag in re(&TRACK, r#"(?is)<track\b[^>]*>"#).find_iter(html) {
        let t = tag.as_str();
        if t.contains("chapters") || t.contains("metadata") {
            continue;
        }
        let Some(src) = src_re.captures(t) else { continue };
        let lang = re(&LANG, r#"(?is)\bsrclang\s*=\s*["']([^"']+)["']"#).captures(t).map(|c| c[1].to_string()).unwrap_or("und".into());
        let u = url_join(page_url, &src[1]);
        let ext = url_ext(&u).unwrap_or_else(|| "vtt".into());
        subtitles.entry(lang).or_default().push(Subtitle { url: u, ext, name: None });
    }

    let ldv = ld_video.cloned().unwrap_or(Value::Null);
    let title = page_title
        .or_else(|| jstr(&ldv, &["name"]))
        .unwrap_or_else(|| "video".into());
    let thumb = meta(html, &["og:image", "twitter:image"])
        .or_else(|| first_str(ldv.get("thumbnailUrl")).or_else(|| first_str(ldv.get("thumbnail"))))
        .map(|t| url_join(page_url, &t));
    let mut headers = BTreeMap::new();
    headers.insert("Referer".to_string(), page_url.to_string());
    let ts = jstr(&ldv, &["uploadDate"]).and_then(|d| util::unix_from_iso(&d));
    Ok(Extracted::Video(Media {
        id: page_id(page_url),
        title,
        extractor: "generic".into(),
        webpage_url: page_url.to_string(),
        description: meta(html, &["og:description", "description"]).or_else(|| jstr(&ldv, &["description"])),
        duration: jstr(&ldv, &["duration"]).and_then(|d| util::parse_duration(&d)),
        timestamp: ts,
        upload_date: jstr(&ldv, &["uploadDate"]).and_then(|d| util::date_from_iso(&d)),
        thumbnail: thumb.clone(),
        thumbnails: thumb.map(|url| vec![Thumbnail { url, width: None, height: None }]).unwrap_or_default(),
        uploader: first_str(ldv.get("author")).or_else(|| first_str(ldv.get("creator"))),
        formats,
        subtitles,
        http_headers: headers,
        ..Default::default()
    }))
}

// ---- Player platforms and hosts (Mux, Cloudflare Stream, Bunny Stream, Dacast, SproutVideo, Vimeo OTT, ...) ----

/// Script and custom-element embeds of the player platforms (their iframes are found by `find_embeds` already).
fn player_marker_embeds(html: &str, out: &mut Vec<String>) {
    static MUX: OnceLock<Regex> = OnceLock::new();
    static CF_SCRIPT: OnceLock<Regex> = OnceLock::new();
    static CF_TAG: OnceLock<Regex> = OnceLock::new();
    static DACAST: OnceLock<Regex> = OnceLock::new();
    static ATTR: OnceLock<Regex> = OnceLock::new();
    let attr_re = re(&ATTR, r#"(?is)\b([a-z][a-z0-9-]*)\s*=\s*(?:"([^"]*)"|'([^']*)')"#);
    let attrs = |tag: &str| -> BTreeMap<String, String> {
        attr_re
            .captures_iter(tag)
            .map(|c| (c[1].to_ascii_lowercase(), html_unescape(c.get(2).or(c.get(3)).map(|m| m.as_str()).unwrap_or(""))))
            .collect()
    };
    // `<mux-player playback-id=... playback-token=... metadata-video-title=...>` (also `<mux-video>`).
    for m in re(&MUX, r#"(?is)<mux-(?:player|video)\b[^>]*\bplayback-id\s*=[^>]*>"#).find_iter(html) {
        let a = attrs(m.as_str());
        let Some(id) = a.get("playback-id").filter(|i| !i.is_empty()) else { continue };
        let title = a.get("metadata-video-title").or(a.get("title"));
        out.push(super::mux::embed_link(id, a.get("playback-token").map(String::as_str), title.map(String::as_str)));
    }
    // Cloudflare Stream: the SDK script with `?video=<id>`, or its `<stream src="<id>">` element.
    for c in re(
        &CF_SCRIPT,
        r#"(?:https?:)?//(?:embed\.|(?:watch|iframe|customer-\w+)\.)?(?:cloudflarestream\.com|videodelivery\.net|bytehighway\.net)/embed/[^"'?#\s]+\.js\?(?:[^"'#\s]*&)?video=([0-9a-f]{32}|eyJ[\w-]+\.[\w-]+\.[\w-]+)"#,
    )
    .captures_iter(html)
    {
        out.push(format!("https://watch.cloudflarestream.com/{}", &c[1]));
    }
    if html.contains("cloudflarestream.com") || html.contains("videodelivery.net") {
        for m in re(&CF_TAG, r#"(?is)<stream\b[^>]*>"#).find_iter(html) {
            if let Some(src) = attrs(m.as_str()).get("src").filter(|s| s.len() == 32 && s.chars().all(|c| c.is_ascii_hexdigit())) {
                out.push(format!("https://watch.cloudflarestream.com/{src}"));
            }
        }
    }
    // Dacast's script embed: `player.dacast.com/js/player.js?contentId=<owner>-vod-<id>`.
    for c in re(&DACAST, r#"player\.dacast\.com/js/player\.js\?contentId=([\w-]+-(?:vod|playlist)-[\w-]+)"#).captures_iter(html) {
        out.extend(super::dacast::link_from_content_id(&c[1]));
    }
}

/// Player hosts that may only play on the page that embeds them, so they get that page as Referer.
fn player_embed_wants_referer(host: &str) -> bool {
    matches!(
        host,
        "iframe.mediadelivery.net"
            | "player.mediadelivery.net"
            | "video.bunnycdn.com"
            | "videos.sproutvideo.com"
            | "embed.vhx.tv"
            | "app.viloud.tv"
            | "player.viloud.tv"
    )
}

#[cfg(test)]
mod player_tests {
    use super::*;

    #[test]
    fn hands_player_platform_embeds_on() {
        let html = r#"<title>Players</title>
            <mux-player playback-id="KX01ZSZ8CXv5SVfVwMZKJTcuBcUQmo1ReS9U5JjoHm4k" metadata-video-title="TodoMVC with Datastar"></mux-player>
            <iframe src="https://player.mux.com/KX01ZSZ8CXv5SVfVwMZKJTcuBcUQmo1ReS9U5JjoHm4k?autoplay=1"></iframe>
            <script src="https://embed.cloudflarestream.com/embed/sdk.latest.js"></script><stream src="5d5bc37ffcf54c9b82e996823bffbb81" controls></stream>
            <iframe src="https://customer-aw5py76sw8wyqzmh.cloudflarestream.com/2463f6d3e06fa29710a337f5f5389fd8/iframe"></iframe>
            <iframe src="https://iframe.mediadelivery.net/embed/113933/e73edec1-e381-4c8b-ae73-717a140e0924?autoplay=false"></iframe>
            <iframe src="https://embed.api.video/vod/vi4blUQJFrYWbaG44NChkH27"></iframe>
            <iframe src="https://videopress.com/embed/kUJmAcSf?hd=1&amp;cover=1"></iframe>
            <iframe src="https://demo.hosted.panopto.com/Panopto/Pages/Embed.aspx?id=26b3ae9e-4a48-4dcc-96ba-0befba08a0fb&autoplay=false"></iframe>
            <script src="https://player.dacast.com/js/player.js?contentId=acae82153ef4d7a7344ae4eaa86af534-vod-1c6143e3-5a06-371d-8695-19b96ea49090"></script>
            <iframe src="https://embed.vhx.tv/videos/2251259?api=1"></iframe>"#;
        let Extracted::Playlist(pl) = from_html("https://blog.example/p", html).unwrap() else { panic!() };
        let urls: Vec<_> = pl.entries.iter().map(|e| e.url.as_str()).collect();
        let r = "#dx-referer=https%3A%2F%2Fblog.example%2Fp";
        assert_eq!(
            urls,
            vec![
                "https://player.mux.com/KX01ZSZ8CXv5SVfVwMZKJTcuBcUQmo1ReS9U5JjoHm4k?autoplay=1".to_string(),
                "https://customer-aw5py76sw8wyqzmh.cloudflarestream.com/2463f6d3e06fa29710a337f5f5389fd8/iframe".into(),
                format!("https://iframe.mediadelivery.net/embed/113933/e73edec1-e381-4c8b-ae73-717a140e0924?autoplay=false{r}"),
                "https://embed.api.video/vod/vi4blUQJFrYWbaG44NChkH27".into(),
                "https://videopress.com/embed/kUJmAcSf?hd=1&cover=1".into(),
                "https://demo.hosted.panopto.com/Panopto/Pages/Embed.aspx?id=26b3ae9e-4a48-4dcc-96ba-0befba08a0fb&autoplay=false".into(),
                format!("https://embed.vhx.tv/videos/2251259?api=1{r}"),
                "https://watch.cloudflarestream.com/5d5bc37ffcf54c9b82e996823bffbb81".into(),
                "https://iframe.dacast.com/vod/acae82153ef4d7a7344ae4eaa86af534/1c6143e3-5a06-371d-8695-19b96ea49090".into(),
            ]
        );
        // A lone `<mux-player>` keeps its title in the link.
        let html = r#"<mux-player playback-id="JBuasdg35Hw7tYmTe9k68QLPQKixL300YsWHDz5Flit8" metadata-video-title="Demo"></mux-player>"#;
        match from_html("https://muxvideo.example/", html).unwrap() {
            Extracted::Url { url } => assert_eq!(url, "https://player.mux.com/JBuasdg35Hw7tYmTe9k68QLPQKixL300YsWHDz5Flit8?metadata-video-title=Demo"),
            other => panic!("{other:?}"),
        }
    }
}

// ---- end of player platforms ----

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_video_in_a_page() {
        let html = r#"<html><head><meta property="og:title" content="Clip"><meta property="og:video" content="/v/clip.mp4">
            <script>var cfg = {"hls":"https:\/\/cdn.example\/live\/master.m3u8?t=1"};</script></head>
            <body><video src="blob:xyz"><track kind="captions" src="/subs/en.vtt" srclang="en"></video><source src="clip-720.webm" type="video/webm"></body></html>"#;
        let Extracted::Video(m) = from_html("https://example.org/watch/42", html).unwrap() else { panic!() };
        assert_eq!(m.title, "Clip");
        assert_eq!(m.id, "42");
        let urls: Vec<_> = m.formats.iter().map(|f| (f.url.as_str(), f.protocol)).collect();
        assert!(urls.contains(&("https://example.org/v/clip.mp4", Protocol::Https)));
        assert!(urls.contains(&("https://example.org/watch/clip-720.webm", Protocol::Https)));
        assert!(urls.contains(&("https://cdn.example/live/master.m3u8?t=1", Protocol::M3u8)));
        assert_eq!(m.subtitles["en"][0].url, "https://example.org/subs/en.vtt");
    }

    #[test]
    fn json_ld_video_object() {
        let html = r#"<script type="application/ld+json">{"@context":"https://schema.org","@graph":[{"@type":"WebPage"},
            {"@type":"VideoObject","name":"Talk","contentUrl":"https://cdn.example/talk.mp4","duration":"PT1M30S",
             "uploadDate":"2024-03-09T10:00:00Z","thumbnailUrl":["https://cdn.example/t.jpg"],"author":{"@type":"Person","name":"Ann"}}]}</script>"#;
        let Extracted::Video(m) = from_html("https://example.org/talks/talk.html", html).unwrap() else { panic!() };
        assert_eq!(m.title, "Talk");
        assert_eq!(m.id, "talk");
        assert_eq!(m.duration, Some(90.0));
        assert_eq!(m.upload_date.as_deref(), Some("20240309"));
        assert_eq!(m.thumbnail.as_deref(), Some("https://cdn.example/t.jpg"));
        assert_eq!(m.uploader.as_deref(), Some("Ann"));
        assert_eq!(m.formats[0].url, "https://cdn.example/talk.mp4");
        // An audio page.
        let html = r#"<meta property="og:audio" content="https://cdn.example/ep1"><meta property="og:title" content="Ep 1">"#;
        let Extracted::Video(m) = from_html("https://pod.example/ep1", html).unwrap() else { panic!() };
        assert!(m.formats[0].is_audio_only());
    }

    #[test]
    fn hands_embeds_to_their_extractor() {
        let html = r#"<iframe src="https://www.youtube.com/embed/dQw4w9WgXcQ?rel=0"></iframe><meta property="og:video:url" content="https://www.youtube.com/embed/dQw4w9WgXcQ">"#;
        match from_html("https://blog.example/post", html).unwrap() {
            Extracted::Url { url } => assert_eq!(url, "https://www.youtube.com/watch?v=dQw4w9WgXcQ"),
            other => panic!("{other:?}"),
        }
        assert!(from_html("https://blog.example/post", "<p>no video</p>").is_err());
        // Embeds win over loose media links, and several make a playlist.
        let html = r#"<title>Roundup</title><video autoplay muted src="/bg.mp4"></video>
            <iframe data-src="//player.vimeo.com/video/76979871?autoplay=1" src="about:blank"></iframe>
            <iframe src="https://w.soundcloud.com/player/?url=https%3A//api.soundcloud.com/tracks/293&color=ff5500"></iframe>
            <div class="wistia_embed wistia_async_lerfe4f796"></div>
            <script src="https://cdn.jwplayer.com/players/nPripu9l-ALJ3XQCI.js"></script>
            <video-js data-account="1752604059001" data-player="S13cJdUBz" data-embed="default" data-video-id="5718313430001"></video-js>
            <script src="//players.brightcove.net/1752604059001/S13cJdUBz_default/index.min.js"></script>
            <script>kWidget.embed({"targetId":"k","wid":"_1770401","uiconf_id":37307382,"entry_id":"0_58u8kme7"});</script>
            <img class="vidyard-player-embed" src="x.jpg" data-uuid="oTDMPlUv--51Th455G5u7Q" data-v="4">
            <script async src="https://telegram.org/js/telegram-widget.js" data-telegram-post="durov/43"></script>
            <iframe src="https://framatube.org/videos/embed/9c9de5e8-0a1e-484a-b099-e80766180a6d"></iframe>
            <iframe src="https://www.google.com/maps/embed?pb=1"></iframe>"#;
        let Extracted::Playlist(pl) = from_html("https://blog.example/roundup", html).unwrap() else { panic!() };
        let urls: Vec<_> = pl.entries.iter().map(|e| e.url.as_str()).collect();
        assert_eq!(pl.title, "Roundup");
        assert_eq!(
            urls,
            vec![
                "https://player.vimeo.com/video/76979871?autoplay=1#dx-referer=https%3A%2F%2Fblog.example%2Froundup",
                "https://api.soundcloud.com/tracks/293",
                "https://framatube.org/videos/embed/9c9de5e8-0a1e-484a-b099-e80766180a6d",
                "https://fast.wistia.net/embed/iframe/lerfe4f796#dx-referer=https%3A%2F%2Fblog.example%2Froundup",
                "https://cdn.jwplayer.com/v2/media/nPripu9l",
                "https://t.me/durov/43",
                "https://www.kaltura.com/index.php/extwidget/preview/partner_id/1770401/entry_id/0_58u8kme7",
                "https://play.vidyard.com/oTDMPlUv--51Th455G5u7Q",
                "https://players.brightcove.net/1752604059001/S13cJdUBz_default/index.html?videoId=5718313430001#dx-referer=https%3A%2F%2Fblog.example%2Froundup",
            ]
        );
    }
}
