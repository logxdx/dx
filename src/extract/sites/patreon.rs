//! Patreon posts (`patreon.com/posts/<slug>-<id>`, `patreon.com/<creator>/posts/...`, `creation?hid=<id>`) through the
//! posts API the web app uses, as yt-dlp's PatreonIE does: the post's own video (HLS, `post_file`), its video and audio
//! attachments, or the player it embeds (Vimeo, YouTube) handed on. A post for patrons only says so; `--cookies` from a
//! signed-in browser opens the ones that session may see.
//!
//! A creator's page (`patreon.com/<creator>`, `/c/<creator>`, `/cw/<creator>`, `/m/<campaign id>`,
//! `/api/campaigns/<id>`, each optionally with `/posts`) is the playlist of all its posts, newest first.

use crate::extract::util::{
    date_from_unix, enc, host, jnum, jstr, mime_ext, path_parts, query_param, smuggle_referer, unix_from_iso, url_ext, url_join,
};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use regex::Regex;
use serde_json::Value;

pub fn matches(url: &str) -> bool {
    post_id(url).is_some() || campaign(url).is_some()
}

/// Patreon's own pages, which look like a creator's vanity link.
const RESERVED: &[&str] = &[
    "login", "signup", "home", "explore", "search", "about", "pricing", "messages", "settings", "notifications", "library",
    "membership", "memberships", "apps", "privacy", "policy", "policies", "legal", "guidelines", "careers", "press", "create",
    "creators", "product", "products", "start", "join", "checkout", "become-a-patron", "bePatron", "faq", "help", "blog",
    "rss", "posts", "creation", "file", "api", "m", "c", "cw", "user", "collection", "launch", "insights", "edit", "logout",
];

/// A creator's page: the campaign id when the link names it (`/m/<id>`, `/api/campaigns/<id>`), else the vanity name.
#[derive(Debug, PartialEq)]
enum Campaign {
    Id(String),
    Vanity(String),
}

fn campaign(url: &str) -> Option<Campaign> {
    if host(url) != "patreon.com" {
        return None;
    }
    let mut p = path_parts(url);
    if p.last().map(String::as_str) == Some("posts") && p.len() > 1 {
        p.pop();
    }
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let vanity = |s: &str| {
        !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '-') && !RESERVED.contains(&s)
    };
    match p.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["m", id] | ["api", "campaigns", id] if digits(id) => Some(Campaign::Id(id.to_string())),
        ["c" | "cw", v] if vanity(v) => Some(Campaign::Vanity(v.to_string())),
        [v] if vanity(v) => Some(Campaign::Vanity(v.to_string())),
        _ => None,
    }
}

async fn extract_campaign(http: &Http, which: Campaign) -> Result<Extracted> {
    let h = [("Referer", "https://www.patreon.com/")];
    let id = match which {
        Campaign::Id(id) => id,
        Campaign::Vanity(v) => {
            let s = http
                .get_json(&format!("https://www.patreon.com/api/search?q={}&page%5Bsize%5D=5&json-api-version=1.0", enc(&v)), &h)
                .await?;
            let want = format!("/{}", v.to_lowercase());
            s["data"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|d| d["type"] == "campaign-document")
                .filter(|d| jstr(d, &["attributes", "url"]).is_some_and(|u| u.to_lowercase().trim_end_matches('/').ends_with(&want)))
                .find_map(|d| jstr(d, &["id"]).map(|i| i.trim_start_matches("campaign_").to_string()))
                .filter(|i| !i.is_empty())
                .ok_or_else(|| ExtractError::unavailable(format!("Patreon: no creator page named {v}")))?
        }
    };
    let info = http
        .get_json(
            &format!(
                "https://www.patreon.com/api/campaigns/{id}?json-api-use-default-includes=false&fields%5Buser%5D=full_name,url\
                 &fields%5Bcampaign%5D=name,summary,url,patron_count,creation_count,is_nsfw,avatar_photo_url&include=creator&json-api-version=1.0"
            ),
            &h,
        )
        .await
        .unwrap_or_default();
    let user = info["included"].as_array().into_iter().flatten().find(|i| i["type"] == "user").cloned().unwrap_or_default();
    let mut entries = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..500 {
        let mut api = format!(
            "https://www.patreon.com/api/posts?fields%5Bpost%5D=patreon_url,url&filter%5Bcampaign_id%5D={id}&filter%5Bis_draft%5D=false\
             &sort=-published_at&json-api-use-default-includes=false&json-api-version=1.0"
        );
        if let Some(c) = &cursor {
            api.push_str(&format!("&page%5Bcursor%5D={}", enc(c)));
        }
        let d = http.get_json(&api, &h).await?;
        for post in d["data"].as_array().into_iter().flatten() {
            if let Some(u) = jstr(post, &["attributes", "patreon_url"]) {
                entries.push(Entry { url: url_join("https://www.patreon.com/", &u), id: jstr(post, &["id"]), ..Default::default() });
            }
        }
        cursor = jstr(&d, &["meta", "pagination", "cursors", "next"]);
        if cursor.is_none() {
            break;
        }
    }
    let a = &info["data"]["attributes"];
    Ok(Extracted::Playlist(Playlist {
        id: id.clone(),
        title: jstr(a, &["name"]).unwrap_or_else(|| format!("campaign {id}")),
        extractor: "patreon:campaign".into(),
        webpage_url: jstr(a, &["url"]).unwrap_or_else(|| format!("https://www.patreon.com/m/{id}")),
        uploader: jstr(&user, &["attributes", "full_name"]),
        entries,
    }))
}

/// (post id, which item for `#dx-item=N`).
fn post_id(url: &str) -> Option<String> {
    if host(url) != "patreon.com" {
        return None;
    }
    let p = path_parts(url);
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let slug = match p.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["posts", slug] | [_, "posts", slug] => slug.to_string(),
        ["creation"] => return query_param(url, "hid").filter(|h| digits(h)),
        _ => return None,
    };
    let id = slug.rsplit('-').next()?.to_string();
    digits(&id).then_some(id)
}

fn item_of(url: &str) -> Option<usize> {
    url.split_once("#dx-item=").and_then(|(_, n)| n.parse().ok())
}

/// One playable thing in the post: its formats, a name, and a duration.
struct Item {
    formats: Vec<Format>,
    name: Option<String>,
    duration: Option<f64>,
}

fn items_of(d: &Value) -> Vec<Item> {
    let a = &d["data"]["attributes"];
    let mut out = Vec::new();
    let pf = &a["post_file"];
    if let Some(u) = jstr(pf, &["url"]) {
        let name = jstr(pf, &["name"]);
        let ext = name.as_deref().and_then(|n| n.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()));
        let f = match ext.as_deref() {
            Some(e @ ("mp4" | "mov" | "webm" | "m4v" | "mkv" | "mp3" | "m4a" | "wav" | "flac" | "ogg")) => {
                let f = Format::http("source", &u, e);
                if matches!(e, "mp3" | "m4a" | "wav" | "flac" | "ogg") { Some(f.audio_only(e)) } else { Some(f) }
            }
            _ if name.as_deref() == Some("video") || u.contains(".m3u8") => {
                Some(Format::hls("hls", &u).header("Referer", "https://www.patreon.com/"))
            }
            _ => None,
        };
        if let Some(f) = f {
            out.push(Item { formats: vec![f], name, duration: jnum(pf, &["full_content_duration"]).or_else(|| jnum(pf, &["duration"])) });
        }
    }
    for inc in d["included"].as_array().into_iter().flatten().filter(|i| i["type"] == "media") {
        let m = &inc["attributes"];
        let mime = jstr(m, &["mimetype"]).unwrap_or_default();
        let (Some(u), Some(size)) = (jstr(m, &["download_url"]), m["size_bytes"].as_u64()) else { continue };
        if !(mime.starts_with("video/") || mime.starts_with("audio/")) {
            continue;
        }
        let name = jstr(m, &["file_name"]);
        let ext = mime_ext(&mime).map(str::to_string).or_else(|| url_ext(&u)).unwrap_or_else(|| "mp4".into());
        let mut f = Format::http("attachment", &u, &ext);
        f.filesize = Some(size);
        if mime.starts_with("audio/") {
            f = f.audio_only(&ext);
        }
        out.push(Item { formats: vec![f], name, duration: None });
    }
    out
}

/// The embedded player's address, made one dx's extractors read (Vimeo's page link becomes its player link).
fn embed_of(d: &Value) -> Option<String> {
    let u = jstr(&d["data"]["attributes"]["embed"], &["url"])?;
    let vimeo = Regex::new(r"//(?:www\.)?vimeo\.com/(\d+)(?:/([0-9a-f]+))?").ok()?;
    if let Some(c) = vimeo.captures(&u) {
        let mut p = format!("https://player.vimeo.com/video/{}", &c[1]);
        if let Some(h) = c.get(2) {
            p.push_str(&format!("?h={}", h.as_str()));
        }
        return Some(smuggle_referer(&p, "https://www.patreon.com/"));
    }
    Some(u)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if post_id(url).is_none() {
        if let Some(c) = campaign(url) {
            return extract_campaign(http, c).await;
        }
    }
    let id = post_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let api = format!(
        "https://www.patreon.com/api/posts/{id}?include=campaign,user,attachments_media&json-api-version=1.0&json-api-use-default-includes=false\
         &fields%5Bpost%5D=title,content,embed,image,post_file,published_at,like_count,current_user_can_view\
         &fields%5Bmedia%5D=download_url,mimetype,size_bytes,file_name&fields%5Buser%5D=full_name,url&fields%5Bcampaign%5D=name,url"
    );
    let (status, d) = http.get_json_status(&api, &[("Referer", "https://www.patreon.com/")]).await?;
    if status == 404 {
        return Err(ExtractError::new("NOT_FOUND", "Patreon: this post was not found"));
    }
    if status >= 400 || d["data"].is_null() {
        return Err(ExtractError::new("HTTP_STATUS", format!("Patreon answered {status}")));
    }
    let a = &d["data"]["attributes"];
    let items = items_of(&d);
    if items.is_empty() {
        if let Some(e) = embed_of(&d) {
            return Ok(Extracted::Url { url: e });
        }
        if a["current_user_can_view"].as_bool() == Some(false) {
            return Err(ExtractError::login("this Patreon post is for patrons only; pass --cookies from a signed-in session that may see it"));
        }
        return Err(ExtractError::unavailable("this Patreon post has no video or audio"));
    }
    let included = |t: &str| d["included"].as_array().into_iter().flatten().find(|i| i["type"] == t).cloned().unwrap_or(Value::Null);
    let user = included("user");
    let campaign = included("campaign");
    let title = jstr(a, &["title"]).map(|t| t.trim().to_string()).unwrap_or_else(|| format!("post {id}"));
    let ts = jstr(a, &["published_at"]).and_then(|t| unix_from_iso(&t));
    let page = format!("https://www.patreon.com/posts/{id}");
    let uploader = jstr(&user, &["attributes", "full_name"]).or_else(|| jstr(&campaign, &["attributes", "name"]));
    let one = |it: &Item, n: usize, many: bool| Media {
        id: if many { format!("{id}-{n}") } else { id.clone() },
        title: if many { it.name.clone().filter(|s| s != "video").unwrap_or_else(|| format!("{title} ({n})")) } else { title.clone() },
        extractor: "patreon".into(),
        webpage_url: page.clone(),
        uploader: uploader.clone(),
        uploader_id: jstr(&user, &["id"]),
        channel: jstr(&campaign, &["attributes", "name"]),
        channel_id: jstr(&campaign, &["id"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: it.duration,
        like_count: a["like_count"].as_u64(),
        thumbnail: jstr(a, &["image", "large_url"]).or_else(|| jstr(a, &["image", "url"])),
        formats: it.formats.clone(),
        ..Default::default()
    };
    if let Some(n) = item_of(url) {
        let it = items.get(n.saturating_sub(1)).ok_or_else(|| ExtractError::unavailable(format!("this post has no item {n}")))?;
        return Ok(Extracted::Video(one(it, n, true)));
    }
    if items.len() == 1 {
        return Ok(Extracted::Video(one(&items[0], 1, false)));
    }
    Ok(Extracted::Playlist(Playlist {
        id: id.clone(),
        title: title.clone(),
        extractor: "patreon".into(),
        webpage_url: page.clone(),
        uploader,
        entries: items
            .iter()
            .enumerate()
            .map(|(i, it)| Entry {
                url: format!("{page}#dx-item={}", i + 1),
                id: Some(format!("{id}-{}", i + 1)),
                title: it.name.clone(),
                duration: it.duration,
                uploader: None,
            })
            .collect(),
    }))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn ids() {
        assert_eq!(super::post_id("https://www.patreon.com/posts/video-sketchbook-32452882").as_deref(), Some("32452882"));
        assert_eq!(super::post_id("https://www.patreon.com/posts/743933").as_deref(), Some("743933"));
        assert_eq!(super::post_id("https://www.patreon.com/loish/posts/x-32452882").as_deref(), Some("32452882"));
        assert_eq!(super::post_id("https://www.patreon.com/creation?hid=1682498").as_deref(), Some("1682498"));
        assert_eq!(super::post_id("https://www.patreon.com/loish"), None);
    }

    #[test]
    fn campaigns() {
        use super::{campaign, Campaign};
        assert_eq!(campaign("https://www.patreon.com/dissonancepod/"), Some(Campaign::Vanity("dissonancepod".into())));
        assert_eq!(campaign("https://www.patreon.com/dissonancepod/posts"), Some(Campaign::Vanity("dissonancepod".into())));
        assert_eq!(campaign("https://www.patreon.com/m/4767637/posts"), Some(Campaign::Id("4767637".into())));
        assert_eq!(campaign("https://www.patreon.com/api/campaigns/4243769"), Some(Campaign::Id("4243769".into())));
        assert_eq!(campaign("https://www.patreon.com/c/OgSog/posts"), Some(Campaign::Vanity("OgSog".into())));
        assert_eq!(campaign("https://www.patreon.com/cw/anythingelse"), Some(Campaign::Vanity("anythingelse".into())));
        assert_eq!(campaign("https://www.patreon.com/login"), None);
        assert_eq!(campaign("https://www.patreon.com/posts/video-sketchbook-32452882"), None);
        assert_eq!(campaign("https://www.patreon.com/creation?hid=1682498"), None);
        assert!(super::matches("https://www.patreon.com/loish"));
    }

    #[test]
    fn items_and_embeds() {
        let d = json!({"data": {"attributes": {"post_file": {"name": "video", "url": "https://stream.mux.com/x.m3u8?token=t", "duration": 5.0},
            "embed": {"url": "https://vimeo.com/391366663/bdd96d1995"}}},
            "included": [{"type": "media", "attributes": {"download_url": "https://c10.patreonusercontent.com/a.mp3", "mimetype": "audio/mpeg", "size_bytes": 9, "file_name": "a.mp3"}},
                         {"type": "media", "attributes": {"download_url": "https://c10.patreonusercontent.com/i.png", "mimetype": "image/png", "size_bytes": 9}}]});
        let it = super::items_of(&d);
        assert_eq!(it.len(), 2);
        assert_eq!(it[0].formats[0].protocol, crate::extract::Protocol::M3u8);
        assert!(it[1].formats[0].is_audio_only());
        assert!(super::embed_of(&d).unwrap().starts_with("https://player.vimeo.com/video/391366663?h=bdd96d1995"));
    }
}
