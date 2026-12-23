//! Scrolller (`scrolller.com/<slug>`): a post's video. The page (asked for as `dx/<version>`, which the site serves
//! without its browser check) carries the post in its React Server Components stream; yt-dlp's GraphQL API
//! (`api.scrolller.com/api/v2/graphql`) is tried when it doesn't. Posts mirrored from RedGIFs go to dx's RedGIFs
//! extractor when they hold no file of their own. Image posts answer VIDEO_UNAVAILABLE.

use super::common::{post_json_status, re};
use crate::extract::util::{html_unescape, json_at, jstr, jnum, meta, parse_duration, unix_from_iso, date_from_unix, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};
use serde_json::{json, Value};
use std::sync::OnceLock;

const UA: &str = concat!("dx/", env!("CARGO_PKG_VERSION"));

/// Site pages that aren't posts.
const RESERVED: &[&str] = &["r", "u", "discover", "search", "login", "signup", "settings", "upload", "about", "terms", "privacy", "contact", "api"];

fn slug(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"^https?://(?:www\.)?scrolller\.com/([\w-]+)/?(?:[?#]|$)").captures(url)?;
    let s = c[1].to_string();
    // Posts end in a `-<10 char code>`.
    (!RESERVED.contains(&s.as_str()) && s.contains('-')).then_some(s)
}

pub fn matches(url: &str) -> bool {
    slug(url).is_some()
}

/// The text of every `self.__next_f.push([1,"..."])` chunk of a Next.js page, joined.
fn rsc_text(html: &str) -> String {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r#"(?s)self\.__next_f\.push\(\[1,("(?:[^"\\]|\\.)*")\]\)"#)
        .captures_iter(html)
        .filter_map(|c| serde_json::from_str::<String>(&c[1]).ok())
        .collect()
}

/// The post object whose `url` is `/<slug>` in the page's RSC stream.
fn post_from_page(html: &str, slug: &str) -> Option<Value> {
    let text = rsc_text(html);
    let needle = format!("\"url\":\"/{slug}\"");
    let mut from = 0;
    while let Some(i) = text[from..].find(&needle).map(|i| i + from) {
        // The object starts at the nearest `{` before the key.
        if let Some(open) = text[..i].rfind('{') {
            if let Some(v) = json_at(&text, open) {
                if v.get("mediaSources").is_some() {
                    return Some(v);
                }
            }
        }
        from = i + needle.len();
    }
    None
}

fn media(post: &Value, slug: &str, url: &str) -> Result<Extracted> {
    let mut formats = Vec::new();
    let mut thumbnails = Vec::new();
    for s in post["mediaSources"].as_array().into_iter().flatten() {
        let Some(u) = jstr(s, &["url"]) else { continue };
        let ext = url_ext(&u).unwrap_or_default();
        let (w, h) = (jnum(s, &["width"]).map(|x| x as u32), jnum(s, &["height"]).map(|x| x as u32));
        if matches!(ext.as_str(), "jpg" | "jpeg" | "png" | "webp" | "gif") {
            thumbnails.push(Thumbnail { url: u, width: w, height: h });
        } else if !ext.is_empty() {
            let mut f = Format::http(&format!("{ext}-{}", h.unwrap_or(0)), &u, &ext);
            (f.width, f.height) = (w, h);
            if post["hasAudio"].as_bool() == Some(false) {
                f.acodec = Some("none".into());
            }
            formats.push(f);
        }
    }
    if formats.is_empty() {
        if let Some(r) = jstr(post, &["redgifsSource"]).filter(|u| u.starts_with("http")) {
            return Ok(Extracted::Url { url: r });
        }
        return Err(ExtractError::unavailable("Scrolller: this post has no video"));
    }
    let ts = jstr(post, &["createdAt"]).and_then(|t| unix_from_iso(&t));
    Ok(Extracted::Video(Media {
        id: slug.to_string(),
        title: jstr(post, &["title"]).unwrap_or_else(|| slug.to_string()),
        extractor: "Scrolller".into(),
        webpage_url: url.to_string(),
        uploader: jstr(post, &["reddit_posted_by"]).or_else(|| jstr(post, &["username"])),
        channel: jstr(post, &["subredditTitle"]),
        duration: jstr(post, &["duration"]).and_then(|d| parse_duration(&d)),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        age_limit: Some(if post["isNsfw"].as_bool() == Some(true) { 18 } else { 0 }),
        thumbnail: thumbnails.iter().max_by_key(|t| t.width.unwrap_or(0)).map(|t| t.url.clone()),
        thumbnails,
        formats,
        ..Default::default()
    }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let slug = slug(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let page_url = format!("https://scrolller.com/{slug}");
    let page = http.get_text(&page_url, &[("User-Agent", UA)]).await.map(|(_, b)| b);
    let mut challenged = false;
    if let Ok(html) = &page {
        challenged = html.contains("_cf_chl_opt");
        if let Some(post) = post_from_page(html, &slug) {
            let mut r = media(&post, &slug, url)?;
            if let Extracted::Video(m) = &mut r {
                if m.title == slug {
                    if let Some(t) = meta(html, &["og:title"]) {
                        m.title = html_unescape(t.trim_end_matches(" | Scrolller"));
                    }
                }
            }
            return Ok(r);
        }
    }
    // yt-dlp's GraphQL query.
    let q = format!("{{ getSubredditPost(url:\"/{slug}\"){{ id title isNsfw mediaSources{{ url width height }} }} }}");
    let (status, v) = post_json_status(http, "https://api.scrolller.com/api/v2/graphql", &json!({ "query": q }), &[]).await?;
    let post = &v["data"]["getSubredditPost"];
    if status < 400 && post.is_object() {
        return media(post, &slug, url);
    }
    if challenged {
        return Err(ExtractError::blocked("scrolller.com"));
    }
    match page {
        Err(e) if e.code == "NOT_FOUND" => Err(ExtractError::unavailable("Scrolller: no such post")),
        Err(e) => Err(e),
        Ok(_) => Err(ExtractError::unavailable("Scrolller: the page holds no post (removed?)")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(slug("https://scrolller.com/a-helping-hand-1k9pxikxkw").as_deref(), Some("a-helping-hand-1k9pxikxkw"));
        assert_eq!(slug("https://www.scrolller.com/its-all-fun-and-games-cco8jjmoh7?x=1").as_deref(), Some("its-all-fun-and-games-cco8jjmoh7"));
        assert!(slug("https://scrolller.com/r/Raccoons").is_none());
        assert!(slug("https://scrolller.com/discover").is_none());
        assert!(slug("https://scrolller.com/").is_none());
    }

    #[test]
    fn page() {
        let inner = r#"x:{"post":{"__typename":"SubredditPost","id":7989759,"url":"/a-b-c1","title":"A helping hand","isNsfw":false,"hasAudio":false,"duration":"PT15.04S","mediaSources":[{"url":"https://images.scrolller.com/a-540x960.jpg","width":540,"height":960},{"url":"https://yocto.scrolller.com/a.mp4","width":720,"height":1280}]}}"#;
        let html = format!("<script>self.__next_f.push([1,{}])</script>", serde_json::to_string(inner).unwrap());
        let post = post_from_page(&html, "a-b-c1").unwrap();
        let Extracted::Video(m) = media(&post, "a-b-c1", "https://scrolller.com/a-b-c1").unwrap() else { panic!() };
        assert_eq!(m.title, "A helping hand");
        assert_eq!(m.formats.len(), 1);
        assert_eq!(m.formats[0].height, Some(1280));
        assert_eq!(m.duration, Some(15.04));
        assert_eq!(m.age_limit, Some(0));
    }
}
