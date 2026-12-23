//! The FourTube family, one player base (yt-dlp's `FourTubeBaseIE`): 4tube (`4tube.com/videos/<id>/<slug>`,
//! `/embed/<id>`), Fux (`fux.com/video/<id>/<slug>`, `/embed/<id>`), PornTube (`porntube.com/videos/<slug>_<id>`,
//! `/embed/<id>`) and PornerBros (`pornerbros.com/videos/<slug>_<id>`, `/embed/<id>`). The page names a media id and
//! its resolutions (player buttons, the player script's init call, or PornTube's base64 `INITIALSTATE`); the token
//! host signs one MP4 per resolution.
//!
//! These networks were rebuilt into link aggregators (PornTube into a Bang.com front end); the old video links now
//! land on the home page, which answers VIDEO_UNAVAILABLE.

use super::common::{find_all, search, search_html};
use crate::extract::util::{base64_decode, date_from_unix, meta, path_parts, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq)]
enum Site {
    FourTube,
    Fux,
    PornTube,
    PornerBros,
}

impl Site {
    fn name(self) -> &'static str {
        match self {
            Site::FourTube => "4tube",
            Site::Fux => "Fux",
            Site::PornTube => "PornTube",
            Site::PornerBros => "PornerBros",
        }
    }
    fn token_host(self) -> &'static str {
        match self {
            Site::FourTube => "token.4tube.com",
            Site::Fux => "token.fux.com",
            Site::PornTube => "tkn.porntube.com",
            Site::PornerBros => "token.pornerbros.com",
        }
    }
    fn page(self, id: &str) -> String {
        match self {
            Site::FourTube => format!("https://www.4tube.com/videos/{id}/video"),
            Site::Fux => format!("https://www.fux.com/video/{id}/video"),
            Site::PornTube => format!("https://www.porntube.com/videos/video_{id}"),
            Site::PornerBros => format!("https://www.pornerbros.com/videos/video_{id}"),
        }
    }
}

/// (site, video id, whether the link is a full page with a slug).
fn parse(url: &str) -> Option<(Site, String, bool)> {
    let u = url::Url::parse(url).ok()?;
    let h = u.host_str()?.to_ascii_lowercase();
    let (sub, domain) = match h.split_once('.') {
        Some((s @ ("www" | "m"), d)) => (Some(s.to_string()), d.to_string()),
        _ => (None, h.clone()),
    };
    let site = match domain.as_str() {
        "4tube.com" => Site::FourTube,
        "fux.com" => Site::Fux,
        "porntube.com" => Site::PornTube,
        "pornerbros.com" => Site::PornerBros,
        _ => return None,
    };
    let num = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
    let p = path_parts(url);
    let mobile = sub.as_deref() == Some("m");
    match (site, p.as_slice()) {
        (_, [e, id, ..]) if e == "embed" && num(id) => Some((site, id.clone(), false)),
        (Site::FourTube, [v, id, rest @ ..]) if v == "videos" && num(id) => Some((site, id.clone(), !rest.is_empty() && !mobile)),
        (Site::Fux, [v, id, rest @ ..]) if v == "video" && num(id) => Some((site, id.clone(), !rest.is_empty() && !mobile)),
        (Site::PornTube | Site::PornerBros, [v, slug, ..]) if v == "videos" => {
            let (_, id) = slug.rsplit_once('_')?;
            num(id).then(|| (site, id.to_string(), !mobile))
        }
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    parse(url).is_some()
}

/// The media id and resolutions named by the player's quality buttons.
fn buttons(html: &str) -> Option<(String, Vec<String>)> {
    let media = search(html, &[r#"<button[^>]+data-id=["'](\d+)["'][^>]+data-quality="#])?;
    let q = find_all(html, r#"<button[^>]+data-quality=["']([^"']+)["']"#);
    (!q.is_empty()).then_some((media, q))
}

/// The media id and resolutions from the player script's init call `})(<media>, <x>, [<res>, ...])`.
fn player_params(js: &str) -> Option<(String, Vec<String>)> {
    let args = search(js, &[r"\$\.ajax\(url,\ opts\);\s*\}\s*\}\)\(([0-9,\[\] ]+)\)"])?;
    let v: Value = serde_json::from_str(&format!("[{args}]")).ok()?;
    let media = v[0].as_u64()?.to_string();
    let res = v[2].as_array()?.iter().filter_map(|x| x.as_u64().map(|n| n.to_string())).collect::<Vec<_>>();
    (!res.is_empty()).then_some((media, res))
}

/// PornTube's page state: `INITIALSTATE = '<base64 of a URL-encoded JSON>'`, its `page.video`.
fn initial_state(html: &str) -> Option<Value> {
    let b64 = search(html, &[r#"INITIALSTATE\s*=\s*["']([^"']+)["']"#])?;
    let raw = String::from_utf8(base64_decode(&b64)?).ok()?;
    let decoded = url::form_urlencoded::parse(format!("x={}", raw.replace('+', "%2B")).as_bytes()).next()?.1.into_owned();
    let v: Value = serde_json::from_str(&decoded).ok()?;
    Some(v["page"]["video"].clone()).filter(|v| v.is_object())
}

async fn formats(http: &Http, site: Site, page_url: &str, media: &str, res: &[String]) -> Result<Vec<Format>> {
    let api = format!("https://{}/{media}/desktop/{}", site.token_host(), res.join("+"));
    let origin = crate::extract::util::origin(page_url).unwrap_or_default();
    let tokens = http.post_empty(&api, &[("Origin", origin.as_str()), ("Referer", page_url)]).await?;
    let mut out = Vec::new();
    for r in res {
        let Some(u) = tokens[r.as_str()]["token"].as_str() else { continue };
        let mut f = Format::http(&format!("{r}p"), u, "mp4");
        f.height = r.parse().ok();
        out.push(f);
    }
    Ok(out)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (site, id, full) = parse(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let fetch = if full { url.to_string() } else { site.page(&id) };
    let (page_url, html) = http.get_text(&fetch, &[]).await?;
    if url::Url::parse(&page_url).map(|u| u.path() == "/").unwrap_or(false) {
        return Err(ExtractError::unavailable(format!("{}: video {id} is gone (the site sends its link to the home page)", site.name())));
    }
    if matches!(site, Site::PornTube | Site::PornerBros) {
        if let Some(v) = initial_state(&html) {
            let media = v["mediaId"].as_u64().map(|n| n.to_string()).or_else(|| v["mediaId"].as_str().map(str::to_string));
            let res: Vec<String> = v["encodings"].as_array().into_iter().flatten().filter_map(|e| e["height"].as_u64().map(|h| h.to_string())).collect();
            if let Some(media) = media.filter(|_| !res.is_empty()) {
                let formats = formats(http, site, &page_url, &media, &res).await?;
                let ts = v["publishedAt"].as_str().and_then(unix_from_iso);
                let channel = v["channel"]["name"].as_str().map(str::to_string);
                return Ok(Extracted::Video(Media {
                    id,
                    title: v["title"].as_str().unwrap_or("video").to_string(),
                    extractor: site.name().into(),
                    webpage_url: page_url,
                    thumbnail: v["masterThumb"].as_str().map(str::to_string),
                    uploader: v["user"]["username"].as_str().map(str::to_string).or_else(|| channel.clone()),
                    uploader_id: v["user"]["id"].as_u64().or(v["channel"]["id"].as_u64()).map(|n| n.to_string()),
                    channel,
                    channel_id: v["channel"]["id"].as_u64().map(|n| n.to_string()),
                    like_count: v["likes"].as_u64(),
                    view_count: v["playsQty"].as_u64(),
                    duration: v["durationInSeconds"].as_f64(),
                    timestamp: ts,
                    upload_date: ts.map(date_from_unix),
                    age_limit: Some(18),
                    formats,
                    ..Default::default()
                }));
            }
        }
    }
    let (media, res) = match buttons(&html) {
        Some(x) => x,
        None => {
            let js_url = search(&html, &[r#"<script[^>]id=["']playerembed["'][^>]+src=["']([^"']+)["']"#])
                .ok_or_else(|| ExtractError::unavailable(format!("{}: no player on this page", site.name())))?;
            let js_url = crate::extract::util::url_join(&page_url, &js_url);
            let (_, js) = http.get_text(&js_url, &[("Referer", page_url.as_str())]).await?;
            player_params(&js).ok_or_else(|| ExtractError::parse(format!("{}: player script without its parameters", site.name())))?
        }
    };
    let formats = formats(http, site, &page_url, &media, &res).await?;
    let ts = meta(&html, &["uploaddate"]).and_then(|d| unix_from_iso(&d));
    let count = |what: &str| {
        search(&html, &[&format!(r#"<meta[^>]+itemprop="interactionCount"[^>]+content="{what}:([0-9,]+)">"#)]).and_then(|v| v.replace(',', "").parse().ok())
    };
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: meta(&html, &["name", "og:title"]).unwrap_or(id),
        extractor: site.name().into(),
        webpage_url: page_url,
        thumbnail: meta(&html, &["thumbnailurl", "og:image"]),
        uploader: search_html(&html, &[r#"<a class="item-to-subscribe" href="[^"]+/(?:channel|user)s?/[^/"]+" title="Go to ([^"]+) page">"#]),
        uploader_id: search(&html, &[r#"<a class="item-to-subscribe" href="[^"]+/(?:channel|user)s?/([^/"]+)" title="Go to [^"]+ page">"#]),
        view_count: count("UserPlays"),
        like_count: count("UserLikes"),
        duration: meta(&html, &["duration"]).and_then(|d| crate::extract::util::parse_duration(&d)),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        age_limit: Some(18),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(
            parse("http://www.4tube.com/videos/209733/hot-babe-holly-michaels-gets-her-ass-stuffed-by-black"),
            Some((Site::FourTube, "209733".into(), true))
        );
        assert_eq!(parse("http://www.4tube.com/embed/209733"), Some((Site::FourTube, "209733".into(), false)));
        assert_eq!(parse("http://m.4tube.com/videos/209733/hot-babe"), Some((Site::FourTube, "209733".into(), false)));
        assert_eq!(parse("https://www.fux.com/video/195359/awesome-fucking-kitchen-ends-cum-swallow"), Some((Site::Fux, "195359".into(), true)));
        assert_eq!(parse("https://www.fux.com/embed/195359"), Some((Site::Fux, "195359".into(), false)));
        assert_eq!(parse("https://www.porntube.com/videos/teen-couple-doing-anal_7089759"), Some((Site::PornTube, "7089759".into(), true)));
        assert_eq!(parse("https://m.porntube.com/videos/teen-couple-doing-anal_7089759"), Some((Site::PornTube, "7089759".into(), false)));
        assert_eq!(parse("https://www.porntube.com/embed/7089759"), Some((Site::PornTube, "7089759".into(), false)));
        assert_eq!(
            parse("https://www.pornerbros.com/videos/skinny-brunette-takes-big-cock-down-her-anal-hole_181369"),
            Some((Site::PornerBros, "181369".into(), true))
        );
        assert!(!matches("https://www.porntube.com/video/ZzO1tHXkAoT7Alyq/nikki"));
        assert!(!matches("https://www.4tube.com/category/anal"));
    }

    #[test]
    fn player_data() {
        let html = r#"<button data-id="123" data-quality="240">x</button><button data-id="123" data-quality="720">"#;
        assert_eq!(buttons(html), Some(("123".into(), vec!["240".into(), "720".into()])));
        let js = "function(){ $.ajax(url, opts); } })(4567, 1, [360, 1080])";
        assert_eq!(player_params(js), Some(("4567".into(), vec!["360".into(), "1080".into()])));
        // base64 of the URL-encoded {"page":{"video":{"title":"A b","mediaId":9}}}
        let b = "JTdCJTIycGFnZSUyMiUzQSU3QiUyMnZpZGVvJTIyJTNBJTdCJTIydGl0bGUlMjIlM0ElMjJBJTIwYiUyMiUyQyUyMm1lZGlhSWQlMjIlM0E5JTdEJTdEJTdE";
        let v = initial_state(&format!("window.INITIALSTATE = '{b}';")).unwrap();
        assert_eq!(v["title"], "A b");
        assert_eq!(v["mediaId"], 9);
    }
}
