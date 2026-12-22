//! The TNAFlix network, as yt-dlp's TNAFlixNetwork extractors: TNAFlix (`tnaflix.com/<cat>/<slug>/video<id>`),
//! EMPFlix (`empflix.com/<cat>/<slug>/video<id>`, `/videos/<slug>-<id>.html`), MovieFap
//! (`moviefap.com/videos/<hash>/<slug>.html`) and the `player.tnaflix|empflix.com/video/<id>` embeds. MovieFap pages
//! name a player config XML that lists the files; TNAFlix and EMPFlix pages get theirs from the
//! `ajax/video-player/<id>` API (or carry the same `<source>` list themselves).

use super::common::{fetch, ld_video, media, merge_ld, rx, search, search_clean, str_to_int, unescape};
use crate::extract::util::{abs_url, meta, parse_duration};
use crate::extract::{ExtractError, Extracted, Format, Http, Result, Thumbnail};
use std::collections::HashMap;

#[derive(Debug, PartialEq, Clone, Copy)]
enum Site {
    TnaFlix,
    EmpFlix,
    MovieFap,
}

impl Site {
    fn host(self) -> &'static str {
        match self {
            Site::TnaFlix => "tnaflix",
            Site::EmpFlix => "empflix",
            Site::MovieFap => "moviefap",
        }
    }
}

#[derive(Debug, PartialEq)]
enum Kind {
    /// (site, id, display id)
    Video(Site, String, String),
    /// A player embed: (host, id)
    Embed(String, String),
}

fn kind(url: &str) -> Option<Kind> {
    if let Some(c) = rx(r"^https?://player\.(tnaflix|empflix)\.com/video/(\d+)").captures(url) {
        return Some(Kind::Embed(c[1].to_string(), c[2].to_string()));
    }
    if let Some(c) = rx(r"^https?://(?:www\.)?tnaflix\.com/[^/]+/([^/]+)/video(\d+)").captures(url) {
        return Some(Kind::Video(Site::TnaFlix, c[2].to_string(), c[1].to_string()));
    }
    if let Some(c) = rx(r"^https?://(?:www\.)?empflix\.com/(?:videos/(.+?)-|[^/]+/([^/]+)/video)([0-9]+)").captures(url) {
        let display = c.get(1).or(c.get(2)).map(|m| m.as_str().to_string()).unwrap_or_default();
        return Some(Kind::Video(Site::EmpFlix, c[3].to_string(), display));
    }
    if let Some(c) = rx(r"^https?://(?:www\.)?moviefap\.com/videos/([0-9a-f]+)/([^/]+)\.html").captures(url) {
        return Some(Kind::Video(Site::MovieFap, c[1].to_string(), c[2].to_string()));
    }
    None
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// `<input type="hidden" name=... value=...>` pairs (yt-dlp's `_hidden_inputs`).
fn hidden_inputs(page: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for tag in rx(r"(?i)<input\b[^>]*>").find_iter(page) {
        let t = tag.as_str();
        if !rx(r#"(?i)type=["']?hidden"#).is_match(t) {
            continue;
        }
        let name = search(t, &[r#"(?i)\bname=["']([^"']+)"#, r#"(?i)\bid=["']([^"']+)"#]);
        let value = search(t, &[r#"(?i)\bvalue=["']([^"']*)"#]);
        if let (Some(n), Some(v)) = (name, value) {
            out.insert(n, unescape(&v));
        }
    }
    out
}

/// Bare `&`s escaped, so the player's XML parses (yt-dlp's `fix_xml_ampersands`).
fn fix_xml_ampersands(xml: &str) -> String {
    let mut out = String::with_capacity(xml.len());
    let mut rest = xml;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        if rx(r"^(?:amp|lt|gt|quot|apos|#\d+|#x[0-9a-fA-F]+);").is_match(after) {
            out.push('&');
        } else {
            out.push_str("&amp;");
        }
        rest = after;
    }
    out.push_str(rest);
    out
}

fn child_text<'a>(n: roxmltree::Node<'a, 'a>, names: &[&str]) -> Option<String> {
    names
        .iter()
        .find_map(|name| n.children().find(|c| c.has_tag_name(*name)))
        .and_then(|c| c.text())
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
}

/// Formats and thumbnails from the player config XML.
fn parse_config(xml: &str) -> (Vec<Format>, Vec<Thumbnail>) {
    let fixed = fix_xml_ampersands(xml);
    let Ok(doc) = roxmltree::Document::parse(&fixed) else { return (Vec::new(), Vec::new()) };
    let root = doc.root_element();
    let mut formats = Vec::new();
    if let Some(link) = child_text(root, &["videoLink"]) {
        let ext = root
            .children()
            .find(|c| c.has_tag_name("videoConfig"))
            .and_then(|vc| child_text(vc, &["type"]))
            .unwrap_or_else(|| "flv".into());
        formats.push(Format::http("main", &abs_url(&unescape(&link)), &ext));
    }
    for q in root.children().filter(|c| c.has_tag_name("quality")) {
        for item in q.children().filter(|c| c.has_tag_name("item")) {
            let Some(link) = child_text(item, &["videoLink"]) else { continue };
            let res = child_text(item, &["res"]);
            let height = res.as_deref().and_then(|r| search(r, &[r"^(\d+)[pP]"])).and_then(|h| h.parse().ok());
            let mut f = Format::http(res.as_deref().unwrap_or("mp4"), &abs_url(&unescape(&link)), "mp4");
            f.height = height;
            formats.push(f);
        }
    }
    let mut thumbs = Vec::new();
    if let Some(tl) = root.children().find(|c| c.has_tag_name("timeline") || c.has_tag_name("rolloverBarImage")) {
        let pattern = child_text(tl, &["imagePattern", "pattern"]);
        let first = child_text(tl, &["imageFirst", "first"]).and_then(|f| f.parse::<u32>().ok());
        let last = child_text(tl, &["imageLast", "last"]).and_then(|f| f.parse::<u32>().ok());
        if let (Some(p), Some(a), Some(b)) = (pattern, first, last) {
            if a <= b && b - a < 1000 {
                let w = child_text(tl, &["imageWidth"]).and_then(|w| w.parse().ok());
                let h = child_text(tl, &["imageHeight"]).and_then(|w| w.parse().ok());
                for i in a..=b {
                    thumbs.push(Thumbnail { url: abs_url(&p.replace('#', &i.to_string())), width: w, height: h });
                }
            }
        }
    }
    if let Some(t) = child_text(root, &["startThumb"]) {
        thumbs.push(Thumbnail { url: abs_url(&t), ..Default::default() });
    }
    (formats, thumbs)
}

/// Formats and the poster from the network's `<source>` list (the ajax player, or the page itself).
fn parse_sources(html: &str) -> (Vec<Format>, Option<String>) {
    let mut formats: Vec<Format> = Vec::new();
    for c in rx(r#"<source src="([^"]+)""#).captures_iter(html) {
        let u = abs_url(&unescape(&c[1]));
        if formats.iter().any(|f| f.url == u) {
            continue;
        }
        let base = u.split(['?', '#']).next().unwrap_or(&u).rsplit('/').next().unwrap_or("").to_string();
        let height = search(&base, &[r"-(\d+)p\."]);
        let ext = base.rsplit('.').next().unwrap_or("mp4").to_string();
        let fid = height.as_ref().map(|h| format!("{h}p")).unwrap_or_else(|| base.split('.').next().unwrap_or("mp4").to_string());
        let mut f = Format::http(&fid, &u, &ext);
        f.height = height.and_then(|h| h.parse().ok());
        formats.push(f);
    }
    let poster = search(html, &[r#"data-poster="([^"]+)""#]).map(|p| abs_url(&unescape(&p)));
    (formats, poster)
}

async fn video(http: &Http, url: &str, site: Site, id: &str, _display: &str) -> Result<Extracted> {
    let host = site.host();
    let page_url = url.replacen("http://", "https://", 1);
    let (final_url, page) = fetch(http, host, &page_url, &[]).await?;
    let inputs = hidden_inputs(&page);
    let mut cfg = search(
        &page,
        &[
            r#"flashvars\.config\s*=\s*escape\("([^"]+)""#,
            r#"<input[^>]+name="config\d?" value="([^"]+)""#,
            r#"config\s*=\s*["']((?:https?:)?//[^"']+)["']"#,
        ],
    )
    .map(|c| abs_url(&unescape(&c)))
    .or_else(|| inputs.get("config").cloned());
    if cfg.is_none() {
        if let (Some(vkey), Some(nkey)) = (inputs.get("vkey"), inputs.get("nkey")) {
            cfg = Some(format!(
                "https://cdn-fck.{host}.com/{host}/{vkey}.fid?key={}&VID={id}&premium=1&vip=1&alpha=",
                crate::extract::util::enc(nkey)
            ));
        }
    }
    let mut ld = None;
    let (formats, thumbnails) = if let Some(cfg) = cfg {
        let (_, xml) = http.get_text(&cfg, &[("Referer", &final_url)]).await?;
        parse_config(&xml)
    } else {
        let player = http
            .get_json(&format!("https://www.{host}.com/ajax/video-player/{id}"), &[("Referer", &final_url)])
            .await
            .ok()
            .and_then(|j| j["html"].as_str().map(str::to_string))
            .unwrap_or_default();
        let (mut f, mut poster) = parse_sources(&player);
        if f.is_empty() {
            (f, poster) = parse_sources(&page);
        }
        ld = ld_video(&page);
        (f, poster.map(|url| Thumbnail { url, ..Default::default() }).into_iter().collect())
    };
    if formats.is_empty() {
        return Err(ExtractError::unavailable(format!("{host}: the video has no files")));
    }
    let (title_re, desc_re, uploader_re): (&[&str], &str, &str) = match site {
        Site::TnaFlix => (
            &[r"(?i)<title>(.+?) - (?:TNAFlix Porn Videos|TNAFlix\.com)</title>"],
            r"(?s)>Description:</[^>]+>(.+?)<",
            r#"<span>by\s*<a[^>]+\bhref=["']/profile/[^>]+>([^<]+)<"#,
        ),
        Site::EmpFlix => (
            &[r#"<input[^>]+name="title" value="([^"]+)""#],
            r"(?s)>Description:</[^>]+>(.+?)<",
            r#"<span>by\s*<a[^>]+\bhref=["']/profile/[^>]+>([^<]+)<"#,
        ),
        Site::MovieFap => (
            &[r#"<input[^>]+name="title" value="([^"]+)""#],
            r#"<input[^>]+name="description" value="([^"]+)""#,
            r#"<input[^>]+name="username" value="([^"]+)""#,
        ),
    };
    let title = search(&page, title_re)
        .or_else(|| meta(&page, &["og:title"]))
        .map(|t| unescape(t.trim()))
        .or_else(|| ld.as_ref().and_then(|l| l["name"].as_str().map(unescape)))
        .ok_or_else(|| ExtractError::parse(format!("{host}: no title")))?;
    let mut m = media(host, id, &title, &final_url);
    // The second patterns follow the sites' current markup.
    m.description = search_clean(&page, &[desc_re, r#"(?s)<p class="video-detail-description"><b>Description</b>:(.+?)</p>"#]);
    m.uploader = search_clean(
        &page,
        &[uploader_re, r#"(?s)video-detail-badges.*?<a class="badge[^"]*" href="https?://(?:www\.)?(?:tna|emp)flix\.com/profile/[^"]+">([^<]+)</a>"#],
    );
    m.duration = meta(&page, &["duration"]).and_then(|d| parse_duration(&d));
    if site == Site::MovieFap {
        m.view_count = search(&page, &[r"<br>Views\s*<strong>([\d,.]+)</strong>"]).and_then(|v| str_to_int(&v));
    }
    m.thumbnail = thumbnails.last().map(|t| t.url.clone());
    m.thumbnails = thumbnails;
    if let Some(ld) = &ld {
        merge_ld(&mut m, ld);
    }
    m.formats = formats;
    Ok(Extracted::Video(m))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Embed(host, id) => Ok(Extracted::Url { url: format!("https://www.{host}.com/category/{id}/video{id}") }),
        Kind::Video(site, id, display) => video(http, url, site, &id, &display).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds() {
        assert_eq!(kind("https://player.tnaflix.com/video/6538"), Some(Kind::Embed("tnaflix".into(), "6538".into())));
        assert_eq!(kind("http://player.empflix.com/video/33051"), Some(Kind::Embed("empflix".into(), "33051".into())));
        assert_eq!(
            kind("http://www.tnaflix.com/porn-stars/Carmella-Decesare-striptease/video553878"),
            Some(Kind::Video(Site::TnaFlix, "553878".into(), "Carmella-Decesare-striptease".into()))
        );
        assert_eq!(
            kind("http://www.empflix.com/amateur-porn/Amateur-Finger-Fuck/video33051"),
            Some(Kind::Video(Site::EmpFlix, "33051".into(), "Amateur-Finger-Fuck".into()))
        );
        assert_eq!(
            kind("http://www.empflix.com/videos/Amateur-Finger-Fuck-33051.html"),
            Some(Kind::Video(Site::EmpFlix, "33051".into(), "Amateur-Finger-Fuck".into()))
        );
        assert_eq!(
            kind("http://www.moviefap.com/videos/be9867c9416c19f54a4a/experienced-milf-amazing-handjob.html"),
            Some(Kind::Video(Site::MovieFap, "be9867c9416c19f54a4a".into(), "experienced-milf-amazing-handjob".into()))
        );
        // The embed resolves to a link the TNAFlix pattern takes.
        assert!(matches!(kind("https://www.tnaflix.com/category/6538/video6538"), Some(Kind::Video(Site::TnaFlix, ..))));
        assert!(kind("https://www.tnaflix.com/teen-porn").is_none());
    }

    #[test]
    fn config_xml() {
        let xml = "<?xml version=\"1.0\"?><flixV2><videoConfig><type>mp4</type></videoConfig><quality><item><res>240p</res>\
            <videoLink>https://sl.example.com/a-240p.mp4?rs=1&rb=2</videoLink></item></quality>\
            <startThumb>https://img.example.com/20.jpg</startThumb><rolloverBarImage><first>1</first><last>3</last>\
            <pattern>//img.example.com/#.jpg</pattern></rolloverBarImage></flixV2>";
        let (f, t) = parse_config(xml);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].url, "https://sl.example.com/a-240p.mp4?rs=1&rb=2");
        assert_eq!(f[0].height, Some(240));
        assert_eq!(t.len(), 4);
        assert_eq!(t[0].url, "https://img.example.com/1.jpg");
        assert_eq!(fix_xml_ampersands("a&b&amp;c&#38;"), "a&amp;b&amp;c&#38;");
    }

    #[test]
    fn sources() {
        let html = r#"<video data-poster="https://img/x.jpg"><source src="https://sl/65/educational-xxx-video-240p.mp4?rs=1&amp;s=2" type="video/mp4">"#;
        let (f, p) = parse_sources(html);
        assert_eq!(f[0].format_id, "240p");
        assert_eq!(f[0].url, "https://sl/65/educational-xxx-video-240p.mp4?rs=1&s=2");
        assert_eq!(p.as_deref(), Some("https://img/x.jpg"));
        let inputs = hidden_inputs(r#"<input type="hidden" id="title" name="title" value="A &amp; B" />"#);
        assert_eq!(inputs["title"], "A & B");
    }
}
