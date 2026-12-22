//! IGN: videos (`<region>.ign.com/videos/[YYYY/MM/DD/]<slug>`, also `pcmag.com/videos/...`), video listings
//! (`ign.com/videos[?filter=...]`), the regional sites' players (`me.ign.com/<lang>/<slug>/<id>/video/...`) and
//! articles (`ign.com/articles/...`, `<region>.ign.com/<lang>/feature/<id>/<slug>`), which list the videos they
//! carry. IGN's old public API is gone, so the video data is read from the page (Next.js); IGN refuses a browser
//! User-Agent from a non-browser client, so dx asks as `dx/<version>`.

use super::common::{attr, next_data, DX_UA};
use crate::extract::util::{date_from_unix, host, html_unescape, jnum, jstr, meta, path_parts, query_param, unix_from_iso, url_join, url_ext};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Thumbnail};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

#[derive(Debug, PartialEq)]
enum Kind {
    Video(String),
    List(String),
    Player(String),
    Article(String),
}

fn is_ign(h: &str) -> bool {
    h == "ign.com" || h.ends_with(".ign.com")
}

fn kind(url: &str) -> Option<Kind> {
    let h = host(url);
    let p = path_parts(url);
    let ps: Vec<&str> = p.iter().map(String::as_str).collect();
    if is_ign(&h) || h == "pcmag.com" {
        if ps.first() == Some(&"videos") {
            let rest = &ps[1..];
            let rest = if rest.len() >= 4 && rest[..3].iter().all(|s| s.chars().all(|c| c.is_ascii_digit())) { &rest[3..] } else { rest };
            return Some(match rest.first() {
                Some(slug) => Kind::Video(slug.to_string()),
                None => Kind::List(query_param(url, "filter").unwrap_or_else(|| "all".into())),
            });
        }
    }
    if !is_ign(&h) {
        return None;
    }
    // `[<lang>/]<slug>/<id>/(video|trailer)/...`
    let off = usize::from(ps.first().is_some_and(|s| s.len() == 2 && s.chars().all(|c| c.is_ascii_lowercase())));
    if let [_, id, kind, ..] = &ps[off.min(ps.len())..] {
        if id.chars().all(|c| c.is_ascii_digit()) && matches!(*kind, "video" | "trailer") && ps.len() >= off + 3 {
            return Some(Kind::Player(id.to_string()));
        }
    }
    if ps.first() == Some(&"articles") {
        let rest = &ps[1..];
        let rest = if rest.len() >= 4 && rest[..3].iter().all(|s| s.chars().all(|c| c.is_ascii_digit())) { &rest[3..] } else { rest };
        return rest.first().map(|s| Kind::Article(s.to_string()));
    }
    if let Some(i) = ps.iter().position(|s| *s == "feature") {
        if ps.get(i + 1).is_some_and(|s| s.chars().all(|c| c.is_ascii_digit())) {
            return ps.get(i + 2).map(|s| Kind::Article(s.to_string()));
        }
    }
    None
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn ua() -> [(&'static str, &'static str); 1] {
    [("User-Agent", DX_UA)]
}

/// The bitrate (kbit/s) in an IGN rendition's file name (`<id>-500000-<ts>-w.mp4`).
fn tbr_from_name(u: &str) -> Option<f64> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"-(\d{5,})-\d+-w\.mp4").unwrap());
    re.captures(u).and_then(|c| c[1].parse::<f64>().ok()).map(|b| b / 1000.0)
}

fn strip_tags(s: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    html_unescape(&RE.get_or_init(|| Regex::new(r"<[^>]+>").unwrap()).replace_all(s, "")).trim().to_string()
}

/// A video from IGN's page data (`page.video`: `content`, `videoMetadata`, `assets`) or the old API's shape
/// (`videoId`, `refs`, `assets`, `metadata`).
fn media_from(video: &Value, display: &str, page_url: &str) -> Option<Media> {
    let content = &video["content"];
    let vm = if video["videoMetadata"].is_object() { &video["videoMetadata"] } else { &video["metadata"] };
    let mut formats = Vec::new();
    if let Some(u) = jstr(vm, &["m3uUrl"]).or_else(|| jstr(video, &["refs", "m3uUrl"])) {
        formats.push(Format::hls("hls", &u));
    }
    for a in video["assets"].as_array().into_iter().flatten() {
        let Some(u) = jstr(a, &["url"]) else { continue };
        let h = jnum(a, &["height"]).map(|x| x as u32);
        let mut f = Format::http(&h.map(|h| format!("http-{h}p")).unwrap_or("http".into()), &u, &url_ext(&u).unwrap_or("mp4".into()));
        f.height = h;
        f.width = jnum(a, &["width"]).map(|x| x as u32);
        f.fps = jnum(a, &["fps"]).or_else(|| jnum(a, &["frame_rate"]));
        f.tbr = jnum(a, &["bitrate"]).map(|b| b / 1000.0).or_else(|| tbr_from_name(&u));
        formats.push(f);
    }
    if let Some(u) = jstr(video, &["system", "mezzanineUrl"]) {
        let mut f = Format::http("mezzanine", &u, &url_ext(&u).unwrap_or("mp4".into()));
        f.preference = Some(1);
        formats.push(f);
    }
    if formats.is_empty() {
        return None;
    }
    let id = jstr(content, &["v3Id"]).or_else(|| jstr(video, &["videoId"])).or_else(|| jstr(content, &["id"])).unwrap_or(display.to_string());
    let title = jstr(vm, &["longTitle"]).or_else(|| jstr(content, &["title"])).or_else(|| jstr(vm, &["title"])).or_else(|| jstr(vm, &["name"]));
    let ts = jstr(content, &["publishDate"]).or_else(|| jstr(vm, &["publishDate"])).and_then(|d| unix_from_iso(&d));
    let thumb = jstr(content, &["feedImage", "url"]).or_else(|| video["thumbnails"].as_array().and_then(|a| a.iter().find_map(|t| jstr(t, &["url"]))));
    let mut tags: Vec<String> = content["attributes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| jstr(a, &["attribute", "name"]))
        .collect();
    tags.extend(video["tags"].as_array().into_iter().flatten().filter_map(|t| jstr(t, &["displayName"]).map(|s| s.trim().to_string())));
    tags.dedup();
    Some(Media {
        id,
        title: title.unwrap_or(display.to_string()).trim().to_string(),
        extractor: "ign.com".into(),
        webpage_url: page_url.to_string(),
        description: jstr(vm, &["descriptionHtml"]).or_else(|| jstr(vm, &["description"])).map(|d| strip_tags(&d)),
        duration: jnum(vm, &["duration"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), width: None, height: None }).collect(),
        thumbnail: thumb,
        tags,
        formats,
        ..Default::default()
    })
}

async fn video(http: &Http, url: &str, slug: &str) -> Result<Extracted> {
    let (page_url, html) = http.get_text(url, &ua()).await?;
    let next = next_data(&html).ok_or_else(|| ExtractError::parse("IGN: no video data in the page"))?;
    let v = next.pointer("/props/pageProps/page/video").ok_or_else(|| ExtractError::unavailable("IGN: video not found (expired?)"))?;
    if let Some(live) = jstr(v, &["videoMetadata", "livestreamUrl"]) {
        if jstr(v, &["videoMetadata", "m3uUrl"]).is_none() && v["assets"].as_array().is_none_or(|a| a.is_empty()) {
            return Ok(Extracted::Url { url: live });
        }
    }
    media_from(v, slug, &page_url).map(Extracted::Video).ok_or_else(|| ExtractError::unavailable("IGN: no video files for this video"))
}

/// The `/videos/<slug>` links of a listing's `content-feed-grid` section.
fn grid_links(base: &str, html: &str) -> Vec<String> {
    static SEC: OnceLock<Regex> = OnceLock::new();
    let sec = SEC.get_or_init(|| Regex::new(r#"(?s)<section\b[^>]+\bclass\s*=\s*['"](?:[\w-]+\s+)*?content-feed-grid(?:\s[^'"]*)?['"][^>]*>(.+?)</section[^>]*>"#).unwrap());
    let grid = sec.captures(html).map(|c| c[1].to_string()).unwrap_or_default();
    static A: OnceLock<Regex> = OnceLock::new();
    let a = A.get_or_init(|| Regex::new(r#"<a\b[^>]+\bhref\s*=\s*["'](/videos/(?:\d{4}/\d{2}/\d{2}/)?[^"'?#]+)["']"#).unwrap());
    let mut out: Vec<String> = Vec::new();
    for c in a.captures_iter(&grid) {
        let u = url_join(base, &c[1]);
        if !out.contains(&u) {
            out.push(u);
        }
    }
    out
}

/// A regional IGN player page (`.../<id>/video/embed`): IGN video data in `data-settings` (old) or `data-json`
/// (current: `mediaFiles` by height), or an embedded third-party player.
async fn player(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let mut u = url::Url::parse(url).map_err(|_| ExtractError::unsupported(url))?;
    let path = u.path().trim_end_matches('/').to_string();
    let base = path.rsplit_once('/').map(|(a, _)| a).unwrap_or(&path).to_string();
    u.set_path(&format!("{base}/embed"));
    u.set_query(None);
    let embed = u.to_string();
    let (final_url, html) = http.get_text(&embed, &ua()).await?;
    if let Some(ign) = query_param(&final_url, "url") {
        return Ok(Extracted::Url { url: ign });
    }
    if let Some(m) = embed_media(&html, id, url) {
        return Ok(Extracted::Video(m));
    }
    if let Some(src) = iframe_links(&html).into_iter().next() {
        return Ok(Extracted::Url { url: src });
    }
    if final_url.trim_end_matches('/') != embed.trim_end_matches('/') {
        return Ok(Extracted::Url { url: final_url });
    }
    Err(ExtractError::unavailable("IGN: no video in this player"))
}

/// The video of a player page's `data-video-id` element. Its attributes hold JSON that may contain `>`, so they are
/// read from the element's start onwards.
fn embed_media(html: &str, id: &str, url: &str) -> Option<Media> {
    static DIV: OnceLock<Regex> = OnceLock::new();
    let div = DIV.get_or_init(|| Regex::new(r"<[a-z]+\b[^>]*?\bdata-video-id\s*=").unwrap());
    let start = div.find(html)?.start();
    let tag: String = html[start..].chars().take(200_000).collect();
    if let Some(v) = attr(&tag, "data-settings").and_then(|s| serde_json::from_str::<Value>(&s).ok()) {
        if let Some(m) = media_from(&v["video"], id, url) {
            return Some(m);
        }
    }
    let j = attr(&tag, "data-json").and_then(|s| serde_json::from_str::<Value>(&s).ok())?;
    player_json(&j, id, url)
}

/// The current regional player's `data-json`.
fn player_json(j: &Value, id: &str, url: &str) -> Option<Media> {
    let mut formats = Vec::new();
    if let Some(u) = jstr(j, &["m3u8"]) {
        formats.push(Format::hls("hls", &u));
    }
    for (h, u) in j["mediaFiles"].as_object().into_iter().flatten() {
        let Some(u) = u.as_str() else { continue };
        let mut f = Format::http(&format!("http-{h}p"), u, "mp4");
        f.height = h.parse().ok();
        f.tbr = tbr_from_name(u);
        formats.push(f);
    }
    if formats.is_empty() {
        return None;
    }
    formats.sort_by_key(|f| f.height.unwrap_or(0));
    let thumb = jstr(j, &["poster"]);
    Some(Media {
        id: formats.iter().find_map(|f| {
            static RE: OnceLock<Regex> = OnceLock::new();
            RE.get_or_init(|| Regex::new(r"/([0-9a-f]{32})-").unwrap()).captures(&f.url).map(|c| c[1].to_string())
        })
        .unwrap_or(id.to_string()),
        title: jstr(j, &["title"]).map(|t| html_unescape(&t)).unwrap_or(id.to_string()),
        extractor: "IGNVideo".into(),
        webpage_url: url.to_string(),
        thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), width: None, height: None }).collect(),
        thumbnail: thumb,
        formats,
        ..Default::default()
    })
}

/// Third-party players embedded in a page (YouTube, Vimeo, Brightcove, Facebook...), and IGN video short codes.
fn iframe_links(html: &str) -> Vec<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"(?:\[(?:ignvideo\s+url|youtube\s+clip_id)|<iframe[^>]+src)=["']([^"']+)["']"#).unwrap());
    let mut out: Vec<String> = Vec::new();
    for c in re.captures_iter(html) {
        let mut u = html_unescape(&c[1]);
        if u.starts_with("//") {
            u = format!("https:{u}");
        }
        let h = host(&u);
        let wanted = matches!(h.as_str(), "youtube.com" | "youtube-nocookie.com" | "player.vimeo.com" | "players.brightcove.net" | "facebook.com" | "imdb.com")
            || (is_ign(&h) && u.contains("/videos/"));
        if wanted && !out.contains(&u) {
            out.push(u);
        }
    }
    out
}

async fn article(http: &Http, url: &str, slug: &str) -> Result<Extracted> {
    let (page_url, html) = http.get_text(url, &ua()).await?;
    let mut entries: Vec<String> = Vec::new();
    let next = next_data(&html).unwrap_or(Value::Null);
    if let Some(s) = jstr(&next, &["props", "pageProps", "page", "heroVideoContentSlug"]) {
        entries.push(format!("https://www.ign.com/videos/{s}"));
    }
    for u in iframe_links(&html) {
        if !entries.contains(&u) {
            entries.push(u);
        }
    }
    if entries.is_empty() {
        return Err(ExtractError::unavailable("IGN: no video in this article"));
    }
    static POST: OnceLock<Regex> = OnceLock::new();
    let post = POST.get_or_init(|| Regex::new(r#"\bdata-post-id\s*=\s*["']([\da-f]+)["']"#).unwrap());
    let id = post
        .captures(&html)
        .map(|c| c[1].to_string())
        .or_else(|| jstr(&next, &["props", "pageProps", "page", "id"]))
        .unwrap_or(slug.to_string());
    static SUFFIX: OnceLock<Regex> = OnceLock::new();
    let title = meta(&html, &["og:title"]).map(|t| SUFFIX.get_or_init(|| Regex::new(r"\s+-\s+IGN\s*$").unwrap()).replace(&t, "").to_string());
    Ok(Extracted::Playlist(Playlist {
        id,
        title: title.unwrap_or(slug.to_string()),
        extractor: "IGNArticle".into(),
        webpage_url: page_url,
        uploader: None,
        entries: entries.into_iter().map(|url| Entry { url, ..Default::default() }).collect(),
    }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Video(slug) => video(http, url, &slug).await,
        Kind::Player(id) => player(http, url, &id).await,
        Kind::Article(slug) => article(http, url, &slug).await,
        Kind::List(filter) => {
            let (page_url, html) = http.get_text(url, &ua()).await?;
            let entries: Vec<Entry> = grid_links(&page_url, &html).into_iter().map(|url| Entry { url, ..Default::default() }).collect();
            if entries.is_empty() {
                return Err(ExtractError::unavailable("IGN: no videos in this listing"));
            }
            Ok(Extracted::Playlist(Playlist { id: filter.clone(), title: filter, extractor: "ign.com".into(), webpage_url: page_url, uploader: None, entries }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(kind("http://www.ign.com/videos/2013/06/05/the-last-of-us-review"), Some(Kind::Video("the-last-of-us-review".into())));
        assert_eq!(kind("https://www.ign.com/videos/is-a-resident-evil-4-remake-on-the-way-ign-daily-fix"), Some(Kind::Video("is-a-resident-evil-4-remake-on-the-way-ign-daily-fix".into())));
        assert_eq!(kind("http://www.pcmag.com/videos/2015/01/06/010615-whats-new-now"), Some(Kind::Video("010615-whats-new-now".into())));
        assert_eq!(kind("https://www.ign.com/videos?filter=games"), Some(Kind::List("games".into())));
        assert_eq!(kind("https://www.ign.com/videos"), Some(Kind::List("all".into())));
        assert_eq!(kind("http://me.ign.com/en/videos/112203/video/how-hitman-aims-to-be-different-than-every-other-s"), Some(Kind::Player("112203".into())));
        assert_eq!(kind("https://me.ign.com/ar/ratchet-clank-rift-apart/144327/trailer/embed"), Some(Kind::Player("144327".into())));
        assert_eq!(kind("http://adria.ign.com/sherlock-season-4/9687/trailer/embed"), Some(Kind::Player("9687".into())));
        assert_eq!(kind("http://me.ign.com/en/feature/15775/100-little-things-in-gta-5-that-will-blow-your-mind"), Some(Kind::Article("100-little-things-in-gta-5-that-will-blow-your-mind".into())));
        assert_eq!(kind("http://www.ign.com/articles/2014/08/15/rewind-theater-wild-trailer-gamescom-2014?watch"), Some(Kind::Article("rewind-theater-wild-trailer-gamescom-2014".into())));
        assert_eq!(kind("https://www.ign.com/articles/2021-mvp-named-in-puppy-bowl-xvii"), Some(Kind::Article("2021-mvp-named-in-puppy-bowl-xvii".into())));
        assert_eq!(kind("https://www.ign.com/games/the-last-of-us"), None);
        assert_eq!(kind("https://www.pcmag.com/news/x"), None);
    }

    #[test]
    fn page_shapes() {
        let v = serde_json::json!({
            "content": {"v3Id": "8f862beef863986b2785559b9e1aa599", "title": "The Last of Us Review", "publishDate": "2013-06-05T14:00:00.000Z",
                "attributes": [{"attribute": {"name": "Action"}}], "feedImage": {"url": "https://a/t.jpg"}},
            "videoMetadata": {"descriptionHtml": "<p>Best &amp; one</p>", "duration": 440, "m3uUrl": "https://a/master.m3u8"},
            "assets": [{"url": "https://a/x/640/8f86-500000-1438351962-w.mp4", "width": 640, "height": 360, "fps": 29}]
        });
        let m = media_from(&v, "the-last-of-us-review", "u").unwrap();
        assert_eq!(m.id, "8f862beef863986b2785559b9e1aa599");
        assert_eq!(m.upload_date.as_deref(), Some("20130605"));
        assert_eq!(m.description.as_deref(), Some("Best & one"));
        assert_eq!(m.formats.len(), 2);
        assert_eq!(m.formats[1].tbr, Some(500.0));
        let j = serde_json::json!({"title": "How Hitman", "mediaFiles": {"720": "https://a/1280/e9be7ea899a9bbfc0674accc22a36cc8-2500000-1-w.mp4", "360": "https://a/640/e9be7ea899a9bbfc0674accc22a36cc8-500000-1-w.mp4"}, "m3u8": ""});
        let m = player_json(&j, "112203", "u").unwrap();
        assert_eq!(m.id, "e9be7ea899a9bbfc0674accc22a36cc8");
        assert_eq!(m.formats[0].height, Some(360));
        let page = r#"<figure class="v" data-video-id="112203" data-json='{&quot;title&quot;: &quot;A &gt; B&quot;, &quot;mediaFiles&quot;: {&quot;360&quot;: &quot;https://a/640/e9be7ea899a9bbfc0674accc22a36cc8-500000-1-w.mp4&quot;}}'></div>"#;
        assert_eq!(embed_media(page, "112203", "u").unwrap().title, "A > B");
        let grid = r#"<section class="x content-feed-grid"><a class="a" href="/videos/one-video">1</a><a href="/videos/one-video">1</a><a href="/videos/2013/06/05/two">2</a></section>"#;
        assert_eq!(grid_links("https://www.ign.com/videos", grid), vec!["https://www.ign.com/videos/one-video", "https://www.ign.com/videos/2013/06/05/two"]);
        assert_eq!(iframe_links(r#"<iframe src="//www.youtube.com/embed/abc"></iframe> [ignvideo url="https://www.ign.com/videos/x"]"#), vec!["https://www.youtube.com/embed/abc", "https://www.ign.com/videos/x"]);
    }
}
